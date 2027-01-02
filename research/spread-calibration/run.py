"""Runs the stages of the spread, holding-time fee and toxicity calibration, and re-runs sibling studies under the calibrated values.

Run a stage from a virtualenv that has `requirements.txt` installed, in this directory:

    python -I run.py spreads                    per-market lag moves and spread tiers
    python -I run.py latency [--workers 3]      the latency rule on every sampled hour
    python -I run.py scaled [--workers 3]       BTC-USD's latency rule at a range of spreads
    python -I run.py fee                        the holding-time fee's proposal and requirements
    python -I run.py frontier                   a family of fee schedules against latency takes
    python -I run.py fx_tiers                   what FX and index first tiers leave
    python -I run.py toxicity                   the toxicity score's calibration
    python -I run.py carrot                     the volume tiers and what recycling a wallet forfeits
    python -I run.py attacks [--workers 3]      the unpriced-spell measure at the calibrated spreads
    python -I run.py per_market --paths 2000    BTC-USD and ETH-USD alone at 100x margin
    python -I run.py gaps                       close-out gaps at the first band's margins
    python -I run.py retained --paths 1000      the retained NAV on current and target flow
    python -I run.py report                     results/report.md
    python -I run.py owner_fee                  the fee function across the admitted bases and discounts
    python -I run.py owner_latency              crypto latency takes at the launch fee
    python -I run.py owner_fx [--workers 3]     FX and index latency takes at the candidate first tiers
    python -I run.py owner_unprice [--workers 3]  unpriced pairs at each tier's fee
    python -I run.py owner_income --paths 1000  the honest share on the corrected income model
    python -I run.py owner_report               results/owner_values.md and owner_criterion.json
    python -I run.py floors                     each market's markout-spread floor
    python -I run.py order_limits               the resting-order limits by volume tier

Each stage reads only committed data and the results of earlier stages. Each stage is deterministic.
The stages that re-run the rogue-operator study and the cap calibration use their code and data in
place. This module writes only into its own `results/` directory.
"""

import argparse
import csv
import gzip
import io
import json
import sys
from multiprocessing import Pool
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
RESULTS = HERE / "results"


def write_gz(path: Path, rows: list[dict]):
    """Writes `rows` to `path` as a gzipped CSV, with the columns sorted and a fixed gzip timestamp, so that equal rows give equal bytes."""
    keys = sorted({k for r in rows for k in r})
    with path.open("wb") as raw, gzip.GzipFile(fileobj=raw, mode="wb", mtime=0) as gz, io.TextIOWrapper(gz, newline="") as fh:
        w = csv.DictWriter(fh, fieldnames=keys)
        w.writeheader()
        w.writerows(rows)


def read_gz(path: Path) -> list[dict]:
    """Returns the rows of the gzipped CSV at `path`. Every value is a string."""
    with gzip.open(path, "rt") as fh:
        return list(csv.DictReader(fh))


def stage_spreads(args):
    """Measures each market's lag moves, proposes its spread tiers, and writes `lag_moves.json`, `spreads.json` and `spread_tiers.toml`."""
    from calib import spreads, volatility

    moves = volatility.lag_moves()
    rows = spreads.calibrate(moves)
    (RESULTS / "lag_moves.json").write_text(json.dumps(moves, indent=1))
    (RESULTS / "spreads.json").write_text(json.dumps(rows, indent=1))
    (RESULTS / "spread_tiers.toml").write_text(spreads.toml_lines(rows))
    print(f"{len(rows)} markets; rho {moves['rho']}")


def _latency_job(args):
    """Returns the latency rows of one sampled hour for both index treatments and both stress models.

    The first index treatment, `proxy`, is Coinbase's trades as recorded. The second, `held`, holds the
    index at its last value wherever it sits past the divergence bound from Kraken's (`divergence_clamped`),
    because the engine has no price there. The stress models are `genesis` and `jump`. `args` is the hour
    and the spread as a fraction of the mid.
    """
    from dataclasses import replace

    h, spread = args
    from calib import latency
    from model.paths import divergence_clamped, window_max, window_min

    from calib.jump import with_jump
    from model.stress import levels, min_spread

    held = replace(h, x=divergence_clamped(h.x, h.kraken, DIVERGENCE_BPS))
    rows = []
    for path, index in ((h, "proxy"), (held, "held")):
        for stress, fn in (("genesis", min_spread), ("jump", with_jump(levels))):
            rows += [dict(r, index=index, stress=stress) for r in latency.hour_rows(path, spread, window_max, window_min, fn)]
    return rows


DIVERGENCE_BPS = 25  # the divergence, in basis points from Kraken's last trade, past which the engine has no price
# The first-tier spreads, in basis points, at which the latency strategy runs on BTC-USD with no stress
# minimum. Scaled by each market's lag move, the results give the take that a tighter first tier would
# leave in FX and index markets.
SCALED_SPREADS_BPS = (0.25, 0.5, 1.0, 2.0, 3.0, 5.0)


def _scaled_job(args):
    """Returns the latency rows of one BTC-USD hour at one spread, for the lags 0.25 s and 3 s, with the index held past the divergence bound. `args` is the hour and the spread in basis points."""
    from dataclasses import replace

    h, spread_bps = args
    from calib import latency
    from model.paths import divergence_clamped, window_max, window_min

    held = replace(h, x=divergence_clamped(h.x, h.kraken, DIVERGENCE_BPS))
    rows = latency.hour_rows(held, spread_bps / 1e4, window_max, window_min, None)
    return [dict(r, spread_bps=spread_bps) for r in rows if r["lag_s"] in (0.25, 3.0)]


def stage_scaled(args):
    """Runs BTC-USD's sampled hours, except the stress hours, at `SCALED_SPREADS_BPS`, and writes `scaled_btc.csv.gz`, which `fx_tiers` reads."""
    from calib.common import use

    use("rogue")
    from model.paths import load_hours

    jobs = [(h, s) for h in load_hours() if h.market == "BTC-USD" and h.stratum != "stress" for s in SCALED_SPREADS_BPS]
    rows = []
    with Pool(args.workers) as pool:
        for i, out in enumerate(pool.imap_unordered(_scaled_job, jobs, chunksize=1), 1):
            rows += out
            if i % 26 == 0:
                print(f"{i}/{len(jobs)}", flush=True)
    rows.sort(key=lambda r: (r["spread_bps"], r["hour"], r["lag_s"], r["hold_s"], r["theta_bps"]))
    write_gz(RESULTS / "scaled_btc.csv.gz", rows)


def stage_latency(args):
    """Runs the latency rule on every sampled hour except the stress hours, and writes `latency_hours.csv.gz`.

    Each hour runs at its market's first-tier spread.
    """
    from calib.common import use

    use("rogue")
    from model.paths import load_hours

    tiers = {r["symbol"]: r["tiers"][0]["bps"] / 1e4 for r in json.loads((RESULTS / "spreads.json").read_text())}
    jobs = [(h, tiers[h.market]) for h in load_hours() if h.stratum != "stress"]
    rows = []
    with Pool(args.workers) as pool:
        for i, out in enumerate(pool.imap_unordered(_latency_job, jobs, chunksize=1), 1):
            rows += out
            if i % 20 == 0:
                print(f"{i}/{len(jobs)} hours", flush=True)
    rows.sort(key=lambda r: (r["index"], r["stress"], r["market"], r["hour"], r["lag_s"], r["hold_s"], r["theta_bps"]))
    write_gz(RESULTS / "latency_hours.csv.gz", rows)
    print(f"{len(rows)} rows")


def latency_year(lag_s: float, index: str = "held", stress: str = "genesis") -> dict:
    """Returns a map from (hold, theta) to the year sums (positive, negative) per unit of size, summed over the crypto markets.

    The weight of a sampled hour is the number of hours in its stratum divided by the number of hours
    sampled from the stratum. The weight is scaled from the year hours that the candles cover to 8,760
    hours. It is also divided by the share of the hour's start times at which a hold fits.
    """
    from calib.common import use

    use("rogue")
    from model.paths import population

    pop = population()
    rows = [r for r in read_gz(RESULTS / "latency_hours.csv.gz") if float(r["lag_s"]) == lag_s and r["index"] == index and r["stress"] == stress]
    counts = {}
    for r in rows:
        if r["hold_s"] == "1" and r["theta_bps"] == "1":
            counts[(r["market"], r["stratum"])] = counts.get((r["market"], r["stratum"]), 0) + 1
    out = {}
    for r in rows:
        strata, year_hours = pop[r["market"]]
        w = strata[int(r["stratum"])] / counts[(r["market"], r["stratum"])] * 8760 / year_hours / max(float(r["covered"]), 1e-9)
        key = (float(r["hold_s"]), float(r["theta_bps"]))
        pos, neg = out.get(key, (0.0, 0.0))
        out[key] = (pos + w * float(r["positive"]), neg + w * float(r["negative"]))
    return out


def latency_market_year(lag_s: float, market: str, index: str = "held", stress: str = "genesis") -> dict:
    """Returns a map from (hold, theta) to one market's year sums (positive, negative, trades) per unit of size.

    The hours are weighted as `latency_year` weights them.
    """
    from calib.common import use

    use("rogue")
    from model.paths import population

    strata, year_hours = population()[market]
    rows = [r for r in read_gz(RESULTS / "latency_hours.csv.gz")
            if r["market"] == market and float(r["lag_s"]) == lag_s and r["index"] == index and r["stress"] == stress]
    counts = {}
    for r in rows:
        if r["hold_s"] == "1" and r["theta_bps"] == "1":
            counts[r["stratum"]] = counts.get(r["stratum"], 0) + 1
    out = {}
    for r in rows:
        w = strata[int(r["stratum"])] / counts[r["stratum"]] * 8760 / year_hours / max(float(r["covered"]), 1e-9)
        key = (float(r["hold_s"]), float(r["theta_bps"]))
        pos, neg, n = out.get(key, (0.0, 0.0, 0.0))
        out[key] = (pos + w * float(r["positive"]), neg + w * float(r["negative"]), n + w * float(r["trades"]))
    return out


# The measured holds of the fee end at 30 minutes, because the sample's hours leave no longer hold. Past
# that, the schedules that `stage_fee` calibrates for each index and stress variant fall linearly in the
# logarithm of the hold. They reach 20% at one hour and the standard 10% at two hours. The keys are holds in
# seconds.
TAIL = {3600.0: 0.20, 7200.0: 0.10}
FAST_BUDGET = 10_000.0  # the most in dollars a day that an honest node's fastest client may make, which is near zero
SIZE = 6.9e6  # the operator's position in each market in dollars, which is 69% of the $10M launch cap


# The operator's honest share a day at launch flow and genesis pricing, without spread income. It is the
# cap calibration's 90-day distributions of $76,058,460.83, divided by 90 days and multiplied by the
# operator's 20% share. The requirements of the fee use it as the launch criterion's yardstick, so that
# they do not depend on the retained-NAV run that uses the fee. `retained.json` gives the shares with
# spread income.
OPERATOR_SHARE_134 = 76_058_460.83 / 90 * 0.20
# The proposed fee schedule. It is the full fee up to 5 minutes. It then falls linearly in the
# logarithm of the hold to the standard 10% at 30 minutes. Strategies that hold for seconds to single-digit
# minutes therefore keep little of their gains. The target client holds for 15 minutes or more and pays
# close to the standard fee.
PROPOSAL = {"peak": 1.0, "held_to_s": 300.0, "until_s": 1800.0}


def proposal_schedule() -> dict[float, float]:
    """Returns the proposed fee schedule, which is `PROPOSAL` as a map from hold in seconds to fee share."""
    from calib import fee

    return fee.family(PROPOSAL["peak"], PROPOSAL["until_s"], PROPOSAL["held_to_s"])


def stage_fee(args):
    """Calibrates the fee schedule of each variant from the latency year totals, and writes `fee.json` with the proposal and its cost to ordinary flow."""
    from calib import fee

    budget = OPERATOR_SHARE_134
    out = {"size_per_market": SIZE, "rogue_budget_per_day": budget, "fast_budget_per_day": FAST_BUDGET, "variants": {}}
    with (HERE.parent / "cap-calibration" / "data" / "derived" / "papertrade_holding.csv").open() as fh:
        holding = list(csv.DictReader(fh))
    for index in ("held", "proxy"):
        for stress in ("genesis", "jump"):
            years = {lag: latency_year(lag, index, stress) for lag in (0.25, 1.0, 3.0)}
            fast = fee.required(years[0.25], SIZE, FAST_BUDGET)
            rogue_ = fee.required(years[3.0], SIZE, budget)
            schedule = fee.envelope(fast, rogue_) | TAIL
            out["variants"][f"{index}/{stress}"] = {
                "required_fast_0.25s": {str(k): v for k, v in fast.items()},
                "required_rogue_3s": {str(k): v for k, v in rogue_.items()},
                "schedule": {str(k): v for k, v in schedule.items()},
                "take": {f"{lag}s": {str(k): v for k, v in fee.schedule_take(y, SIZE, schedule).items()} for lag, y in years.items()},
                "honest_cost": fee.honest_cost(holding, schedule),
            }
    # The proposal is `PROPOSAL`. The variants' envelopes are the schedules that latency arbitrage alone would need.
    schedule = proposal_schedule()
    out["proposal"] = {str(k): v for k, v in schedule.items()}
    out["proposal_honest_cost"] = {"target": fee.honest_cost(holding, schedule, from_s=900.0),
                                   "short": fee.honest_cost(holding, schedule, to_s=900.0),
                                   "all": fee.honest_cost(holding, schedule)}
    (RESULTS / "fee.json").write_text(json.dumps(out, indent=1))
    for k, v in out["variants"].items():
        print(k, v["schedule"], {kk: round(vv, 3) for kk, vv in v["honest_cost"].items()})


def stage_retained(args):
    """Runs the cap calibration's retained-NAV simulation at launch, and writes `retained.json`.

    The simulation covers the genesis's markets on `args.paths` paths. It uses the cap calibration's own model.
    It runs four variants, which are current and target flow, each at the calibrated pricing and at the genesis
    pricing. In the calibrated pricing, every fill pays its market's best-tier spread, and the profit fee
    falls with the holding time. In the genesis pricing, fills pay no spread and the profit fee is the standard 10%.
    """
    derived, bars, flow, markets = cap_inputs()
    from model import expansion, retained, simulate

    n = len(markets.symbols)
    classes = expansion.asset_classes(derived)
    with (derived / "market_mix.csv").open() as fh:
        listed = {r["symbol"] for r in csv.DictReader(fh) if r["listed"] == "True"}
    tiers = {r["symbol"]: r["tiers"][0]["bps"] for r in json.loads((RESULTS / "spreads.json").read_text())}
    schedule = json.loads((RESULTS / "fee.json").read_text())["proposal"]
    fee_schedule = simulate.accounting.HoldFee(points=tuple(sorted((float(h), float(f)) for h, f in schedule.items())), interp="log")
    pricing = {"spread_bps": tuple(tiers[s] for s in markets.symbols), "fee_schedule": fee_schedule}
    from calib import target

    with (derived / "papertrade_holding.csv").open() as fh:
        holding = list(csv.DictReader(fh))
    flows = {"current": flow, "target": target.target_flow(flow, holding)}
    grid = retained.floor_grid(retained.GRID_LOW, retained.GRID_HIGH)
    out = {"paths": args.paths, "target_within_hour_share": target.within_hour_split(holding), "keep_short": target.KEEP_SHORT,
           "variants": {}}
    for name, (flow_name, changes) in (("current flow, spreads and fee", ("current", pricing)),
                                       ("target flow, spreads and fee", ("target", pricing)),
                                       ("current flow, genesis pricing", ("current", {})),
                                       ("target flow, genesis pricing", ("target", {}))):
        scenario = simulate.Scenario(seed=1, paths=args.paths, batch_paths=retained.batch_paths(n), **changes)
        rows = retained.run_variant(scenario, markets, bars, flows[flow_name], classes, listed, n, "baseline", args.paths, grid,
                                    retained.workers_for(n, args.workers))
        answer = retained.retained_nav(rows)
        row = answer["row"]
        out["variants"][name] = {"retained_nav": answer["retained_nav"], "row": row, "rows": rows,
                                 "operator_share_per_day": row["distributed_mean"] / 90 * 0.20 if row else None}
        print(name, answer["retained_nav"], row and row["distributed_mean"], row and row["spread_income_mean"], flush=True)
    (RESULTS / "retained.json").write_text(json.dumps(out, indent=1, default=float))


def stage_toxicity(args):
    """Calibrates the toxicity score for each market on the sampled hours, and writes `toxicity.json`.

    The stage measures two sets of markouts at the score's horizon. The first is the markouts of random fills,
    which are an honest account's noise. The second is the markouts of the fast latency trader, who has a
    lead of 0.25 s and trades moves past twice the best-tier spread. It expresses both in z-units, under two
    markout spreads. The first markout spread is a fixed year-wide sigma. The second is the trailing hour's
    sigma, floored at half of the year-wide sigma. From the markouts, the stage finds the fills that a toxic
    account takes to reach each tier. It also finds the share of honest accounts that ever reach a tier, and
    what diluting the score costs.
    """
    import numpy as np

    from calib import toxicity
    from calib.common import use

    use("rogue")
    from model.paths import load_hours, population

    pop = population()
    tiers = {r["symbol"]: r["tiers"][0]["bps"] / 1e4 for r in json.loads((RESULTS / "spreads.json").read_text())}
    hours = [h for h in load_hours() if h.stratum != "stress"]
    counts = {}
    for h in hours:
        counts[(h.market, h.stratum)] = counts.get((h.market, h.stratum), 0) + 1
    per = {}
    for h in hours:
        rng = np.random.default_rng([h.hour, 615])
        span = h.analysis
        length = span.stop - span.start
        sigma_h = toxicity.hour_sigma(h.x, h.step_s, span.start, length)
        honest = toxicity.random_markouts(h.x, h.step_s, span.start, length, rng)
        k, lag = h.steps(toxicity.HORIZON_S), h.steps(0.25)
        t = np.arange(span.start, span.stop - k, h.steps(0.25))
        known = h.x[t] - h.x[t - lag]
        sel = np.abs(known) >= 2 * tiers[h.market]
        d = np.sign(known[sel])
        attack = d * (h.x[t[sel] + k] - h.x[t[sel] - lag])
        strata, _ = pop[h.market]
        w = strata[h.stratum] / counts[(h.market, h.stratum)]
        per.setdefault(h.market, []).append((w, sigma_h, honest, attack))
    out = {"horizon_s": toxicity.HORIZON_S, "half_life_days": toxicity.HALF_LIFE_DAYS, "min_fills": toxicity.MIN_FILLS,
           "weight_cap": toxicity.WEIGHT_CAP, "tiers": toxicity.Z_TIERS, "markets": {}}
    for m, rows in per.items():
        rng = np.random.default_rng([615, len(m)])
        wsum = sum(r[0] for r in rows)
        year_sigma = float(np.sqrt(sum(r[0] * np.mean(r[2] ** 2) for r in rows) / wsum))
        floor = 0.5 * year_sigma
        res = {"sigma_bps": year_sigma * 1e4, "fast_fills_per_day": sum(r[0] * len(r[3]) for r in rows) / 365}
        for name, sig in (("fixed", lambda r: year_sigma), ("trailing", lambda r: max(r[1], floor))):
            hz = np.concatenate([r[2] / sig(r) for r in rows])
            hp = np.concatenate([np.full(len(r[2]), r[0] / len(r[2])) for r in rows])
            az = np.concatenate([r[3] / sig(r) for r in rows])
            ap = np.concatenate([np.full(len(r[3]), r[0]) for r in rows])
            pooled = rng.choice(hz, size=200000, p=hp / hp.sum())
            edge_z = float((az * ap).sum() / ap.sum())
            kurt = float(((pooled - pooled.mean()) ** 4).mean() / pooled.var() ** 2)
            reach = {str(n): toxicity.honest_reach(pooled, n, rng, accounts=4000) for n in (50, 200, 1000)}
            res[name] = {"honest_sd_z": float(pooled.std()), "honest_kurtosis": kurt, "attack_edge_z": edge_z,
                         "fills_to_tier": {str(z): toxicity.fills_to_tier(edge_z, z) for z, _ in toxicity.Z_TIERS},
                         "honest_reach": reach,
                         "dilution": {str(z): toxicity.dilution_cost_share(edge_z, res["fast_fills_per_day"],
                                                                           tiers[m] * 1e4, year_sigma * 1e4, z)
                                      for z, _ in toxicity.Z_TIERS}}
        out["markets"][m] = res
    (RESULTS / "toxicity.json").write_text(json.dumps(out, indent=1))
    print(json.dumps(out["markets"], indent=1))


def stage_carrot(args):
    """Evaluates the volume tiers, and writes `carrot.json`.

    For each crypto market, the stage finds the dollar limits that each tier's shares give, the cost of
    farming each threshold, and the counted volume of one toxic life. It then runs the latency strategy at
    an honest node's lead of 0.25 s and at the operator's lead of 3 s. For each lead, it finds the best
    result a day for a trader that keeps its wallet and pays the stick. It finds the same for a trader that
    recycles wallets at tier 0. It also finds what recycling gains and forfeits at each one's best size.
    """
    from calib import carrot, fee, toxicity

    schedule = {float(k): v for k, v in json.loads((RESULTS / "fee.json").read_text())["proposal"].items()}
    spreads = {r["symbol"]: r for r in json.loads((RESULTS / "spreads.json").read_text())}
    tox = json.loads((RESULTS / "toxicity.json").read_text())["markets"]
    margins = {m["symbol"]: float(m["margin_tiers"][0]["bps"]) / 1e4 for m in genesis_markets_cached()}
    add_on = toxicity.Z_TIERS[0][1]
    out = {"tiers": [t.__dict__ for t in carrot.TIERS], "days": carrot.DAYS, "min_hold_s": carrot.MIN_HOLD_S,
           "wallet_cost_usd": carrot.WALLET_COST_USD, "add_on_bps": add_on, "markets": {}}
    for m in ("BTC-USD", "ETH-USD", "SOL-USD"):
        sp = spreads[m]
        bound = float(sp["tiers"][0]["up_to"])
        s1, s2 = float(sp["tiers"][0]["bps"]), float(sp["tiers"][1]["bps"])
        market = {"bound": bound, "s1_bps": s1, "s2_bps": s2, "margin": margins[m]}
        sigma_1s = tox[m]["sigma_bps"] / toxicity.HORIZON_S ** 0.5
        farm = carrot.farming_cost_bps(s1, sigma_1s, float(fee.fee_at(schedule, carrot.MIN_HOLD_S)))
        res = {"market": market, "farming_cost_bps": farm,
               "tiers": [{"volume": t.volume, "best_price_usd": t.best_price_share * bound,
                          "max_leverage": t.leverage_share / margins[m], "farming_cost_usd": farm / 1e4 * t.volume,
                          "per_day_cap_usd": t.volume / max(carrot.DAYS[i], 1)} for i, t in enumerate(carrot.TIERS)],
               "toxic_life_volume": carrot.toxic_life_volume(bound, toxicity.MIN_FILLS), "strategies": {}}
        for lag in (0.25, 3.0):
            year = latency_market_year(lag, m)
            res["strategies"][f"{lag}s"] = carrot.best_responses(year, schedule, market, add_on, toxicity.MIN_FILLS, SIZE)
        out["markets"][m] = res
    (RESULTS / "carrot.json").write_text(json.dumps(out, indent=1, default=float))
    for m, r in out["markets"].items():
        print(m, "farm", round(r["farming_cost_bps"], 2), "life", r["toxic_life_volume"])
        for k, v in r["strategies"].items():
            print("  ", k, {kk: (round(vv, 1) if isinstance(vv, float) else vv) for kk, vv in v.items() if not isinstance(vv, dict)})


CRYPTO = ("BTC-USD", "ETH-USD", "SOL-USD")
OPERATOR_KEEPS = 0.8  # the share that the operator keeps of what its own accounts take. The house pays the rest.
FRONTIER_UNTIL_S = (600.0, 900.0, 1200.0, 1800.0, 2700.0, 3600.0)
FRONTIER_PEAK = ((1.0, 1.0), (1.0, 10.0), (1.0, 60.0), (1.0, 300.0), (0.5, 1.0), (0.75, 1.0))  # the (peak fee, hold in seconds up to which it applies) pairs


def latency_takes(schedule: dict, years: dict, markets: dict) -> dict:
    """Returns the latency strategy's best result a day under `schedule`, summed over the crypto markets.

    The result has one total for an honest node's fastest client, with a lead of 0.25 s, and one for the
    operator's own accounts, with a lead of 3 s. Each market's contribution is the better of keeping a wallet
    under the stick and recycling wallets at tier 0 (`carrot.best_responses`).
    """
    from calib import carrot, toxicity

    out = {}
    for lag in (0.25, 3.0):
        total = 0.0
        for m in CRYPTO:
            r = carrot.best_responses(years[(lag, m)], schedule, markets[m], toxicity.Z_TIERS[0][1], toxicity.MIN_FILLS, SIZE)
            total += max(r["keeper"]["per_day"], r["recycler"]["per_day"])
        out[f"{lag}s"] = total
    return out


def crypto_markets() -> dict:
    """Returns, for each crypto market, its first spread tier's size limit, the spreads of its first two tiers in basis points, and its first margin rate."""
    spreads = {r["symbol"]: r for r in json.loads((RESULTS / "spreads.json").read_text())}
    margins = {m["symbol"]: float(m["margin_tiers"][0]["bps"]) / 1e4 for m in genesis_markets_cached()}
    return {m: {"bound": float(spreads[m]["tiers"][0]["up_to"]), "s1_bps": float(spreads[m]["tiers"][0]["bps"]),
                "s2_bps": float(spreads[m]["tiers"][1]["bps"]), "margin": margins[m]} for m in CRYPTO}


def stage_frontier(args):
    """Compares a family of fee schedules, and writes `frontier.json`.

    Each schedule is at a peak fee up to a hold. It then falls linearly in the logarithm of the hold to 10%
    at `until`. For each schedule, the stage finds the extra fee on the gross profit of the target client,
    whose holds are 15 minutes or more. For the short holds, it finds the total fee share on their gross
    profit. It sets both against the latency strategy's best result a day at the calibrated spreads, the size
    tiers and the stick.
    """
    from calib import fee

    with (HERE.parent / "cap-calibration" / "data" / "derived" / "papertrade_holding.csv").open() as fh:
        holding = list(csv.DictReader(fh))
    markets = crypto_markets()
    years = {(lag, m): latency_market_year(lag, m) for lag in (0.25, 3.0) for m in CRYPTO}
    schedules = [("standard 10%", fee.family(fee.BASE, 1.0))]
    schedules += [(f"{peak:.0%} to {held:g} s, 10% at {until / 60:g} min", fee.family(peak, until, held))
                  for until in FRONTIER_UNTIL_S for peak, held in FRONTIER_PEAK if held < until]
    rows = []
    for name, schedule in schedules:
        target = fee.honest_cost(holding, schedule, from_s=900.0)
        short = fee.honest_cost(holding, schedule, to_s=900.0)
        takes = latency_takes(schedule, years, markets)
        rows.append({"schedule": name, "points": {str(k): v for k, v in schedule.items()},
                     "target_extra_share": target["extra_fee_share_of_profit"],
                     "short_fee_share": short["extra_fee_share_of_profit"] + fee.BASE,
                     "fast_take_per_day": takes["0.25s"], "operator_latency_per_day": takes["3.0s"] * OPERATOR_KEEPS})
        print(f"{name:40s} target +{rows[-1]['target_extra_share']:.1%} short {rows[-1]['short_fee_share']:.0%} "
              f"fast ${takes['0.25s']:,.0f} operator ${rows[-1]['operator_latency_per_day']:,.0f}", flush=True)
    (RESULTS / "frontier.json").write_text(json.dumps(rows, indent=1))


FX_TIER_TRIALS_BPS = (0.1, 0.25, 0.5, 1.0)
# The reference spread tiers of an EUR/USD-like market, as (size limit in dollars, spread in basis points).
# The spread is 0.1 bp up to $2M, 1 bp up to $10M, and 3 bps above.
REFERENCE_TIERS = ((2e6, 0.1), (10e6, 1.0), (float("inf"), 3.0))
OPEN_HOURS = {"fx": 24 * 5 * 52, "index": 23 * 5 * 52}  # the hours a year that a market of each asset class is open


def stage_fx_tiers(args):
    """Finds what a tighter first tier would leave to latency arbitrage in FX and index markets, and writes `fx_tiers.json`.

    No tick data exists for these markets. The stage therefore takes each market's moves as BTC-USD's moves
    scaled by the ratio `r` of their busy-hour 3 s moves. The latency strategy's results are homogeneous in
    the scale of the path, the spread and the threshold together. A market's take at spread `s` is then `r`
    times BTC-USD's take at `s / r`, over the market's open hours. The stage reads that take from
    `scaled_btc.csv.gz` by linear interpolation between its spreads.

    The stage uses the proposed fee. It applies the first tier's spread to the whole operator-sized
    position, without the stick or the size tiers. The result is therefore an upper bound on what the tier
    leaves.
    """
    import numpy as np

    from calib import fee
    from calib.common import use

    use("rogue")
    from model.paths import population

    strata, year_hours = population()["BTC-USD"]
    rows = read_gz(RESULTS / "scaled_btc.csv.gz")
    counts = {}
    for r in rows:
        if r["hold_s"] == "1" and r["theta_bps"] == "1" and r["lag_s"] == "3.0" and float(r["spread_bps"]) == SCALED_SPREADS_BPS[0]:
            counts[r["stratum"]] = counts.get(r["stratum"], 0) + 1
    schedule = proposal_schedule()
    year = {}
    for r in rows:
        w = strata[int(r["stratum"])] / counts[r["stratum"]] * 8760 / year_hours / max(float(r["covered"]), 1e-9)
        key = (float(r["spread_bps"]), float(r["lag_s"]), float(r["hold_s"]), float(r["theta_bps"]))
        pos, neg = year.get(key, (0.0, 0.0))
        year[key] = (pos + w * float(r["positive"]), neg + w * float(r["negative"]))
    best = {}  # (spread, lag) -> BTC's best take per unit of size per hour
    for (sp, lag, hold, theta), (pos, neg) in year.items():
        f = float(fee.fee_at(schedule, hold))
        v = ((1 - f) * pos - neg) / 8760
        best[(sp, lag)] = max(best.get((sp, lag), 0.0), v)
    spreads = {r["symbol"]: r for r in json.loads((RESULTS / "spreads.json").read_text())}
    btc_move = spreads["BTC-USD"]["move_3s_p90_bps"]
    out = {"trials_bps": FX_TIER_TRIALS_BPS, "btc_best_per_unit_hour": {f"{k[0]}@{k[1]}": v for k, v in best.items()}, "markets": {}}
    for m, r in spreads.items():
        if r["asset_class"] not in OPEN_HOURS:
            continue
        ratio = r["move_3s_p90_bps"] / btc_move
        res = {"ratio": ratio, "move_3s_p90_bps": r["move_3s_p90_bps"], "needed_bps": r["move_3s_p90_bps"] + r["adverse_bps"],
               "per_day": {}}
        def per_unit_hour(s_bps, lag):
            # Below the smallest measured spread, the take stays at the value for that spread. This underestimates the take.
            xs = np.array(SCALED_SPREADS_BPS)
            ys = np.array([best[(x, lag)] for x in SCALED_SPREADS_BPS])
            return ratio * float(np.interp(s_bps / ratio, xs, ys, left=ys[0], right=0.0))

        days = OPEN_HOURS[r["asset_class"]] / 365
        for s_bps in FX_TIER_TRIALS_BPS:
            res["per_day"][str(s_bps)] = {f"{lag}s": per_unit_hour(s_bps, lag) * SIZE * days for lag in (0.25, 3.0)}
        # The reference tiers for EUR/USD-like markets. Each fill pays the tier of each slice of its size.
        res["per_day"]["reference"] = {}
        for lag in (0.25, 3.0):
            takes = []
            for size in (1e6, 2e6, SIZE, 10e6):
                lo, paid = 0.0, 0.0
                for up_to, bps in REFERENCE_TIERS:
                    part = max(0.0, min(size, up_to) - lo)
                    paid += part * bps
                    lo = up_to
                takes.append(per_unit_hour(paid / size, lag) * size * days)
            res["per_day"]["reference"][f"{lag}s"] = max(takes)
        out["markets"][m] = res
    (RESULTS / "fx_tiers.json").write_text(json.dumps(out, indent=1))
    for m, r in out["markets"].items():
        print(m, round(r["ratio"], 3), {k: {kk: round(vv) for kk, vv in v.items()} for k, v in r["per_day"].items()})


def _unprice_job(args):
    """Returns the unpriced-spell rows of one sampled hour at one first-tier spread. `args` is the hour and the spread as a fraction of the mid."""
    from calib import unprice

    h, s1 = args
    return unprice.hour_rows(h, s1)


def stage_attacks(args):
    """Re-runs the rogue-operator study's unpriced-spell measure at the calibrated first tiers, and writes `attacks.json`.

    The stage runs every sampled hour. It reports the four stress hours apart. It gives the results as year
    totals a day, with the stratified estimates of the rogue-operator study. `calib/report.py` sets the
    results beside the rogue-operator study's results at the genesis values. The changes to the other attack
    classes come from the frontier, the FX check and the rogue-operator study's own results.
    """
    from calib.common import use

    use("rogue")
    from model.paths import load_hours
    from model.report import PAIR_NOTIONAL, Year, unprice_tables

    tiers = {r["symbol"]: r["tiers"][0]["bps"] / 1e4 for r in json.loads((RESULTS / "spreads.json").read_text())}
    hours = load_hours()
    jobs = [(h, tiers[h.market]) for h in hours]
    rows = []
    with Pool(args.workers) as pool:
        for i, out in enumerate(pool.imap_unordered(_unprice_job, jobs, chunksize=1), 1):
            rows += out
            if i % 40 == 0:
                print(f"{i}/{len(jobs)} hours", flush=True)
    sampled = [r for r in rows if r["stratum"] != "stress"]
    table = unprice_tables(sampled, Year())
    stress_day = {}
    for r in rows:
        if r["stratum"] == "stress" and r["kind"] == "causal" and r["spell_s"] == 300 and r["trigger"] == 0.004:
            stress_day[str(r["margin"])] = stress_day.get(str(r["margin"]), 0.0) + r["payoff"] * PAIR_NOTIONAL
    out = {"pair_notional": PAIR_NOTIONAL, "unprice": table, "stress_hours_causal_300s_40bps": stress_day}
    (RESULTS / "attacks.json").write_text(json.dumps(out, indent=1, default=float))
    for r in table:
        if r["kind"] == "causal" and r["spell_s"] == 300 and r["trigger_bps_5s"] == 40:
            print(r["markets"], r["margin"], round(r["usd_year"] / 365), round(r["usd_year_lo"] / 365), round(r["usd_year_hi"] / 365))
    print("stress hours", stress_day)


PER_MARKET = ("BTC-USD", "ETH-USD")  # the markets that the per-market and close-out gap stages cover


def cap_inputs():
    """Returns the cap calibration's data directory, hourly bars, flow and markets, at the genesis margins.

    The genesis margins are 100x on BTC-USD and ETH-USD. The bars cover every market that this study
    calibrated, which are 37 markets. The model prices only the 34 markets that the genesis lists. The flow that
    an unlisted market carried is not moved to the others.
    """
    from calib.common import use

    use("cap")
    import catalogue
    from model import prices, simulate
    from model.expansion import require_profiles
    from model.flow import load, load_mix, with_genesis_profiles

    derived = HERE.parent / "cap-calibration" / "data" / "derived"
    bars, symbols = prices.load_bars(derived / "hourly_bars.npz")
    genesis = catalogue.load_genesis()
    listed = {m["symbol"] for m in genesis["markets"]}
    keep = [i for i, sym in enumerate(symbols) if sym in listed]
    bars, symbols = bars[:, keep], [symbols[i] for i in keep]
    flow = with_genesis_profiles(load(derived), [m for m in genesis["markets"] if m["symbol"] in symbols])
    with (derived / "benchmarks.csv").open() as fh:
        benchmarks = {r["benchmark"]: float(r["bps"]) for r in csv.DictReader(fh)}
    markets = simulate.load_markets(genesis, symbols, load_mix(derived, symbols), bars, benchmarks)
    require_profiles(markets, flow)
    return derived, bars, flow, markets


def stage_per_market(args):
    """Runs BTC-USD and ETH-USD alone at 100x margin, and writes `per_market_100x.json`.

    Each market runs alone at its share of the flow, over the cap calibration's floor grid. The run is the cap
    calibration's per-market stage, and it uses `args.paths` paths. It runs at the genesis pricing and at the
    calibrated spreads and proposed fee. The results sit beside the committed results at 10x margin. For each
    case, the stage finds where rejections end, the chance that NAV ever falls below zero there, and the
    bad debt. Bad debt is the loss from close-outs that gap past an account's balance.
    """
    import numpy as np

    derived, bars, flow, markets = cap_inputs()
    from model import experiments, simulate

    tiers = {r["symbol"]: r["tiers"][0]["bps"] for r in json.loads((RESULTS / "spreads.json").read_text())}
    schedule = proposal_schedule()
    fee_schedule = simulate.accounting.HoldFee(points=tuple(sorted(schedule.items())), interp="log")
    floors = experiments.MARKET_FLOORS[:, None]
    total = np.full(len(experiments.MARKET_FLOORS), experiments.NO_TOTAL_LIMIT)
    out = {"committed_10x": {}, "variants": {}}
    with (HERE.parent / "cap-calibration" / "results" / "per_market_sweep.csv").open() as fh:
        committed = [dict((k, float(v) if k != "symbol" else v) for k, v in r.items()) for r in csv.DictReader(fh)]
    for sym in PER_MARKET:
        mine = sorted((r for r in committed if r["symbol"] == sym), key=lambda r: r["floor"])
        bind = experiments.binding_point(mine)
        out["committed_10x"][sym] = next((r for r in mine if r["floor"] == bind), None)
    for name, changes in (("genesis pricing", {}), ("spreads and fee", {"fee_schedule": fee_schedule})):
        for sym in PER_MARKET:
            i = markets.symbols.index(sym)
            sub = markets.subset([i])
            extra = dict(changes)
            if name == "spreads and fee":
                extra["spread_bps"] = (tiers[sym],)
            scenario = simulate.Scenario(seed=1, paths=args.paths, batch_paths=500, **extra)
            (res,) = simulate.run_many([(scenario, sub, bars, flow, floors, total)], args.workers)
            rows = [{"symbol": sym, "floor": float(f), **experiments.lane_stats(res, lane)} for lane, f in enumerate(experiments.MARKET_FLOORS)]
            bind = experiments.binding_point(rows)
            at = next((r for r in rows if r["floor"] == bind), None)
            out["variants"].setdefault(name, {})[sym] = {"binding_floor": bind, "at_binding": at, "rows": rows}
            print(name, sym, bind, at and {k: at[k] for k in ("p_ever", "p_short", "bad_debt_mean", "bad_debt_p99", "fee_mean", "spread_income_mean")}, flush=True)
    (RESULTS / "per_market_100x.json").write_text(json.dumps(out, indent=1, default=float))


def stage_report(args):
    """Writes `report.md` from the results of the stages, and prints its first 400 characters."""
    from calib import report

    report.write(RESULTS, PROPOSAL, SIZE)
    print((RESULTS / "report.md").read_text()[:400])


GAP_LAGS_S = (1.0, 3.0)
GAP_MARGINS = (0.01, 0.02, 0.05)


def stage_gaps(args):
    """Measures the close-out gaps at the first band's margins, and writes `gaps.json`.

    The cap calibration's hourly bars cannot show these gaps. A position is closed out once its equity falls
    to half its margin. The close-out happens at the index that the engine next prices, which is up to the
    price-lag bound later. Past the other half of the margin, the loss is the house's.

    For each BTC-USD and ETH-USD hour, and at each second, the stage takes the larger of the index's moves in
    either direction over the next `lag`. It counts the seconds a day where that move passes half the margin,
    and it finds the mean excess over half the margin. It gives the seconds a day as a year estimate. For the
    four stress hours, it gives the summed seconds and the summed excess.
    """
    import numpy as np

    from calib.common import use

    use("rogue")
    from model.paths import load_hours, window_max, window_min
    from model.report import Year

    rows, stress = [], {}
    for h in load_hours():
        if h.market not in PER_MARKET:
            continue
        span = h.analysis
        t = np.arange(span.start, span.stop, h.steps(1.0))
        base = {"market": h.market, "hour": h.hour, "stratum": h.stratum}
        for lag in GAP_LAGS_S:
            k = h.steps(lag)
            hi, lo = window_max(h.x, k), window_min(h.x, k)
            t_ok = t[t < len(hi)]
            move = np.maximum(np.expm1(hi[t_ok] - h.x[t_ok]), -np.expm1(lo[t_ok] - h.x[t_ok]))
            for m in GAP_MARGINS:
                over = move > m / 2
                row = dict(base, lag_s=lag, margin=m, seconds=float(over.sum()), excess=float(np.clip(move - m / 2, 0, None).sum()))
                if h.stratum == "stress":
                    key = f"{lag}s@{m}"
                    stress[key] = {"seconds": stress.get(key, {}).get("seconds", 0.0) + row["seconds"],
                                   "excess_sum": stress.get(key, {}).get("excess_sum", 0.0) + row["excess"]}
                else:
                    rows.append(row)
    y = Year()
    out = {"year": [], "stress_hours": stress}
    for lag in GAP_LAGS_S:
        for m in GAP_MARGINS:
            sel = [r for r in rows if r["lag_s"] == lag and r["margin"] == m]
            sec = y.total(sel, lambda r, _: r["seconds"], PER_MARKET)
            exc = y.total(sel, lambda r, _: r["excess"], PER_MARKET)
            out["year"].append({"lag_s": lag, "margin": m, "seconds_per_day": sec.year / 365, "seconds_per_day_hi": sec.year_hi / 365,
                                "mean_excess": exc.year / sec.year if sec.year > 0 else 0.0})
    (RESULTS / "gaps.json").write_text(json.dumps(out, indent=1, default=float))
    for r in out["year"]:
        print(r)
    print(stress)


# The stages that start with `owner_` compute the corrected income model and the headline at the launch
# values. They also run the attacks of the rogue-operator study across the profit-fee bases and the tier
# discounts that the operator's bounds admit.

# The fee bases that the study runs, from launch's 10% to 15%, which is 50% above it. The study runs no base
# below launch's, except `OWNER_CUT_BASE`.
OWNER_BASES = (0.10, 0.1125, 0.125, 0.1375, 0.15)
# A base 50% below launch's, which is the lower limit of the bound on the profit fee. The stages run it only
# to show what a cut of the fee at long holds would cost.
OWNER_CUT_BASE = 0.05
DISCOUNT_STEP = 0.05  # the step of the grid of tier discounts
# The tier whose discount the honest share uses for every account. Tier 3 has the largest discount, so its
# fee is the least that any account can pay past the curve. The honest share is therefore a lower bound over
# every way that the flow can spread across the tiers.
HONEST_TIER = 3


def owner_discounts() -> list[tuple]:
    """Returns every tier-discount table on a grid of 5 percentage points that the bounds admit.

    A table is admitted when no discount is above launch's and the discounts do not fall with the tier.
    Tiers 0 and 1 therefore have no discount. Tier 2 has a discount from 0 to 10%. Tier 3 has a discount from
    tier 2's up to 20%.
    """
    from calib.fee import LAUNCH_DISCOUNTS

    out = []
    for i in range(int(round(LAUNCH_DISCOUNTS[2] / DISCOUNT_STEP)) + 1):
        for j in range(i, int(round(LAUNCH_DISCOUNTS[3] / DISCOUNT_STEP)) + 1):
            out.append((0.0, 0.0, round(i * DISCOUNT_STEP, 4), round(j * DISCOUNT_STEP, 4)))
    return out


def owner_first_tiers() -> dict[str, float]:
    """Returns each launch market's first spread tier in basis points, at the launch values.

    FX and index markets have a first tier in tenths of a basis point (`spreads.best_tier_tenths`). The other
    markets have a first tier in whole basis points.
    """
    from calib import spreads

    out = {}
    for r in json.loads((RESULTS / "spreads.json").read_text()):
        if r["asset_class"] in OPEN_HOURS:
            out[r["symbol"]] = spreads.best_tier_tenths(r["move_3s_p90_bps"], r["adverse_bps"])
        else:
            out[r["symbol"]] = float(r["tiers"][0]["bps"])
    return out


def stage_owner_fee(args):
    """Checks the fee function `fee.d7` on the engine's table, and writes `owner_fee.json`.

    The stage checks every base from launch to 50% above it, with every admitted tier-discount table. It
    checks whether each tier's fee falls with the hold, and whether a higher tier never pays more than a
    lower one. It also finds how far any tier falls below its launch fee at any hold, which shows whether the
    calibrated fee is protected from below. It then runs the same checks at the cut base `OWNER_CUT_BASE`.
    """
    import numpy as np

    from calib import fee

    holds = np.unique(np.concatenate([np.arange(0.0, 3600.0 + 1e-9, 0.01), [h for h, _ in fee.D3_POINTS]]))
    launch = [fee.d7(holds, fee.BASE, d) for d in fee.LAUNCH_DISCOUNTS]
    rows = []
    for base in (OWNER_CUT_BASE,) + OWNER_BASES:
        for ds in owner_discounts():
            tiers = [fee.d7(holds, base, d) for d in ds]
            below = [float((launch[i] - tiers[i]).max()) for i in range(4)]
            rows.append({"base": base, "discounts": ds,
                         "falls_with_hold": all(bool((np.diff(t) <= 1e-12).all()) for t in tiers),
                         "higher_tier_never_pays_more": all(bool((tiers[i + 1] <= tiers[i] + 1e-12).all()) for i in range(3)),
                         "most_below_launch": max(below), "held_from_below": max(below) <= 1e-12,
                         "first_hold_below_launch_s": next((float(holds[np.argmax(launch[i] - tiers[i] > 1e-12)])
                                                            for i in range(4) if below[i] > 1e-12), None)})
    points = {str(h): float(fee.d7(h, fee.BASE, 0.0)) for h in (0.5, 1.0, 1.5, 29.999, 30.0, 300.0, 899.999, 900.0)}
    out = {"points": fee.D3_POINTS, "launch_discounts": fee.LAUNCH_DISCOUNTS, "at_holds_tier_0": points, "rows": rows}
    (RESULTS / "owner_fee.json").write_text(json.dumps(out, indent=1))
    admitted = [r for r in rows if r["base"] >= fee.BASE]
    print(len(admitted), "admitted tables; all fall with the hold:", all(r["falls_with_hold"] for r in admitted),
          "ordered:", all(r["higher_tier_never_pays_more"] for r in admitted), "held from below:", all(r["held_from_below"] for r in admitted))


# Steeper short ends for the hold curve, each reaching 10% at 15 minutes, so that target flow pays nothing
# more. They show what the curve, and not the base, does to the latency takes. Each value is None for the
# launch curve, or the (hold in seconds to which the fee stays full, hold in seconds at which it reaches 10%) pair.
OWNER_CURVES = {"100% to 1 s (D3)": None, "100% to 10 s": (10.0, 900.0), "100% to 60 s": (60.0, 900.0)}


def owner_curve(name: str) -> tuple:
    """Returns the table of (hold, fee) points of the curve `name` in `OWNER_CURVES`."""
    from calib import fee

    return fee.D3_POINTS if OWNER_CURVES[name] is None else fee.curve_points(*OWNER_CURVES[name])


def owner_latency_takes(tier_fee, years: dict, markets: dict) -> dict:
    """Returns the results of `latency_takes` under a fee that depends on the tier, with each crypto market's own result.

    The result maps `"0.25s"` and `"3.0s"` to a `total` and a `markets` map. Each market entry names the
    better strategy and gives its results.

    For each crypto market, the result is the better of keeping a wallet and recycling wallets at tier 0. A
    kept wallet has the tier that its counted volume earns. The result covers an honest node's fastest client,
    with a lead of 0.25 s, and the operator's accounts, with a lead of 3 s. `tier_fee(hold, tier)` gives the fee.
    """
    from calib import carrot, toxicity

    out = {}
    for lag in (0.25, 3.0):
        per = {}
        for m in CRYPTO:
            r = carrot.best_responses(years[(lag, m)], {}, markets[m], toxicity.Z_TIERS[0][1], toxicity.MIN_FILLS, SIZE, tier_fee)
            who = "keeper" if r["keeper"]["per_day"] >= r["recycler"]["per_day"] else "recycler"
            per[m] = {"who": who, **r[who]}
        out[f"{lag}s"] = {"total": sum(v["per_day"] for v in per.values()), "markets": per}
    return out


def stage_owner_latency(args):
    """Measures latency arbitrage on the crypto markets under the launch fee, and writes `owner_latency.json`.

    The stage uses the fee function `fee.d7` on the engine's table at every admitted base and tier-discount
    table. It also runs the cut base `OWNER_CUT_BASE`. It runs the launch curve and the steeper curves of
    `OWNER_CURVES`. For comparison, it runs the log-linear form of the same schedule.
    """
    from calib import fee

    markets = crypto_markets()
    years = {(lag, m): latency_market_year(lag, m) for lag in (0.25, 3.0) for m in CRYPTO}

    def row(base, ds):
        takes = owner_latency_takes(lambda hold, tier: fee.d7(hold, base, ds[tier]), years, markets)
        return {"base": base, "discounts": ds, "operator_per_day": takes["3.0s"]["total"] * OPERATOR_KEEPS,
                "fast_per_day": takes["0.25s"]["total"], "takes": takes}

    grid = [row(base, ds) for base in OWNER_BASES for ds in owner_discounts()]
    curves = {}
    for name in OWNER_CURVES:
        points = owner_curve(name)
        takes = owner_latency_takes(lambda hold, tier, points=points: fee.d7(hold, fee.BASE, fee.LAUNCH_DISCOUNTS[tier], points), years, markets)
        curves[name] = {"points": points, "operator_per_day": takes["3.0s"]["total"] * OPERATOR_KEEPS, "fast_per_day": takes["0.25s"]["total"],
                        "short_fee_share": short_fee_share(points)}
    log = latency_takes(fee.family(1.0, 900.0, 1.0), years, markets)
    out = {"launch": next(r for r in grid if r["base"] == fee.BASE and tuple(r["discounts"]) == fee.LAUNCH_DISCOUNTS),
           "grid": grid, "cut": row(OWNER_CUT_BASE, fee.LAUNCH_DISCOUNTS), "curves": curves,
           "log_linear_d3": {"operator_per_day": log["3.0s"] * OPERATOR_KEEPS, "fast_per_day": log["0.25s"]}}
    (RESULTS / "owner_latency.json").write_text(json.dumps(out, indent=1, default=float))
    for r in grid:
        if r["discounts"] == fee.LAUNCH_DISCOUNTS:
            print(f"base {r['base']:.4f} operator ${r['operator_per_day']:,.0f} fastest ${r['fast_per_day']:,.0f}")
    print("cut", round(out["cut"]["operator_per_day"]), "log-linear", {k: round(v) for k, v in out["log_linear_d3"].items()})
    for name, c in curves.items():
        print(name, round(c["operator_per_day"]), round(c["fast_per_day"]), round(c["short_fee_share"], 3))


def short_fee_share(points: tuple) -> float:
    """Returns the fee on the gross profit of holds under 15 minutes, under the curve `points`.

    The fee is at tier 0 and launch's base, on the holding-time profile of the cap calibration's flow
    (`fee.honest_cost`).
    """
    from calib import fee

    with (HERE.parent / "cap-calibration" / "data" / "derived" / "papertrade_holding.csv").open() as fh:
        holding = list(csv.DictReader(fh))
    return fee.honest_cost(holding, None, to_s=900.0, fee_fn=lambda h: fee.d7(h, fee.BASE, 0.0, points))["extra_fee_share_of_profit"] + fee.BASE


OWNER_FX_SIZES = (2e6, SIZE, 10e6)  # the position sizes in dollars at which the reference tiers are measured


def owner_fx_candidates() -> dict:
    """Returns, for each listed FX and index market, each first-tier candidate as the pairs it is measured at.

    A pair is a position size in dollars and an average spread in basis points. The candidate `tenths` is
    the first tier in tenths of a basis point, and `1 bp` is a first tier of 1 bp. Both are measured on the
    operator-sized position. The candidate `reference` is the reference tiers of `REFERENCE_TIERS`. It is
    measured at each of `OWNER_FX_SIZES`, with a fill paying the tier of each slice of its size.
    """
    tenths = owner_first_tiers()
    listed = {m["symbol"] for m in genesis_markets_cached()}
    out = {}
    for r in json.loads((RESULTS / "spreads.json").read_text()):
        if r["asset_class"] not in OPEN_HOURS or r["symbol"] not in listed:
            continue
        ref = []
        for size in OWNER_FX_SIZES:
            lo, paid = 0.0, 0.0
            for up_to, bps in REFERENCE_TIERS:
                part = max(0.0, min(size, up_to) - lo)
                paid += part * bps
                lo = up_to
            ref.append((size, paid / size))
        out[r["symbol"]] = {"tenths": [(SIZE, tenths[r["symbol"]])], "1 bp": [(SIZE, 1.0)], "reference": ref}
    return out


def owner_fx_btc_year(btc_spreads: list[float], workers: int) -> dict:
    """Returns a map from (spread, lag, hold, theta) to year sums (positive, negative, trades) per unit of size.

    The sums come from BTC-USD's latency strategy on its sampled hours at each of `btc_spreads`, in basis
    points, run as the `scaled` stage runs it. The hours are weighted as `latency_year` weights them.
    """
    from calib.common import use

    use("rogue")
    from model.paths import load_hours, population

    hours = [h for h in load_hours() if h.market == "BTC-USD" and h.stratum != "stress"]
    jobs = [(h, s) for h in hours for s in btc_spreads]
    rows = []
    if workers <= 1:
        for job in jobs:
            rows += _scaled_job(job)
    else:
        with Pool(workers) as pool:
            for out in pool.imap_unordered(_scaled_job, jobs, chunksize=4):
                rows += out
    rows.sort(key=lambda r: (r["spread_bps"], r["hour"], r["lag_s"], r["hold_s"], r["theta_bps"]))  # a fixed order makes the floating-point sums repeat exactly
    strata, year_hours = population()["BTC-USD"]
    counts = {}
    for h in hours:
        counts[h.stratum] = counts.get(h.stratum, 0) + 1
    year = {}
    for r in rows:
        w = strata[int(r["stratum"])] / counts[r["stratum"]] * 8760 / year_hours / max(float(r["covered"]), 1e-9)
        key = (round(float(r["spread_bps"]), 9), float(r["lag_s"]), float(r["hold_s"]), float(r["theta_bps"]))
        pos, neg, n = year.get(key, (0.0, 0.0, 0.0))
        year[key] = (pos + w * float(r["positive"]), neg + w * float(r["negative"]), n + w * float(r["trades"]))
    return year


def owner_fx_market_year(year: dict, btc_spread: float, lag: float, ratio: float, open_share: float) -> dict:
    """Returns a market's map from (hold, theta) to year sums (positive, negative, trades) per unit of size.

    The sums are at the spread that BTC-USD's `btc_spread` stands for. The positive and negative sums are
    `ratio` times BTC-USD's results at that spread. The trades are BTC-USD's trades. The function multiplies
    all three by `open_share`, which is the share of the year's hours that the market is open.
    """
    return {(hold, theta): (ratio * pos * open_share, ratio * neg * open_share, n * open_share)
            for (sp, lg, hold, theta), (pos, neg, n) in year.items() if sp == btc_spread and lg == lag}


def stage_owner_fx(args):
    """Measures latency arbitrage on the FX and index markets at each first-tier candidate, and writes `owner_fx.json`.

    The stage uses the fee function `fee.d7`, at each market's exact spread. A market's take at spread `s` is
    its ratio `r` to BTC-USD's 3 s move, times BTC-USD's take at `s / r`. The stage measures that take on
    BTC-USD's sampled hours at that spread, and does not interpolate it. It gives two measures:
    - `upper` is the measure that `fx_tiers` takes. It applies the candidate's average spread to the whole
      operator-sized position, with no stick and with tier 3's fee past the curve.
    - `best` is the measure of the crypto markets' takes (`carrot.best_responses`). It is the better of keeping
      a wallet under the stick and recycling wallets at tier 0, with each tier's best-price size and fee.
    """
    from calib import carrot, fee, toxicity

    spreads = {r["symbol"]: r for r in json.loads((RESULTS / "spreads.json").read_text())}
    margins = {m["symbol"]: float(m["margin_tiers"][0]["bps"]) / 1e4 for m in genesis_markets_cached()}
    btc_move = spreads["BTC-USD"]["move_3s_p90_bps"]
    candidates = owner_fx_candidates()
    ratio = {m: spreads[m]["move_3s_p90_bps"] / btc_move for m in candidates}
    btc_spreads = sorted({round(s / ratio[m], 9) for m, c in candidates.items() for pts in c.values() for _, s in pts})
    year = owner_fx_btc_year(btc_spreads, args.workers)
    fees = [(base, d3) for base in OWNER_BASES for d3 in sorted({ds[3] for ds in owner_discounts()})]
    out = {"btc_move_bps": btc_move, "sizes": OWNER_FX_SIZES, "fees": fees, "markets": {}}
    for m, cands in candidates.items():
        open_share = OPEN_HOURS[spreads[m]["asset_class"]] / 8760
        first = spreads[m]["genesis_tiers"][0]
        res = {"ratio": ratio[m], "tenths_bps": cands["tenths"][0][1], "candidates": {}}
        for name, pts in cands.items():
            # The candidate's first two tiers and first size limit. The second tier of the `tenths` and `1 bp`
            # candidates is double the first, and the first tier ends at the genesis limit. The reference steps from
            # 0.1 bp to 1 bp at $2M.
            s1 = pts[0][1] if name != "reference" else REFERENCE_TIERS[0][1]
            market = {"bound": REFERENCE_TIERS[0][0] if name == "reference" else float(first["up_to"]), "s1_bps": s1,
                      "s2_bps": REFERENCE_TIERS[1][1] if name == "reference" else 2 * s1, "margin": margins[m]}
            cand = {"points": pts, "market": market, "upper": {}, "best": {}}
            for base, d3 in fees:
                key = f"{base}/{d3}"
                cand["upper"][key], cand["best"][key] = {}, {}
                for lag in (0.25, 3.0):
                    takes = []
                    for size, s in pts:
                        y = owner_fx_market_year(year, round(s / ratio[m], 9), lag, ratio[m], open_share)
                        takes.append(max(max((((1 - float(fee.d7(h, base, d3))) * pos - neg) * size / 365 for (h, _), (pos, neg, _n) in y.items()), default=0.0), 0.0))
                    cand["upper"][key][f"{lag}s"] = max(takes)
                    discounts = (0.0, 0.0, min(fee.LAUNCH_DISCOUNTS[2], d3), d3)
                    y = owner_fx_market_year(year, round(s1 / ratio[m], 9), lag, ratio[m], open_share)
                    r = carrot.best_responses(y, {}, market, toxicity.Z_TIERS[0][1], toxicity.MIN_FILLS, SIZE,
                                              lambda hold, tier, base=base, discounts=discounts: fee.d7(hold, base, discounts[tier]))
                    who = "keeper" if r["keeper"]["per_day"] >= r["recycler"]["per_day"] else "recycler"
                    cand["best"][key][f"{lag}s"] = {"who": who, **r[who]}
            res["candidates"][name] = cand
        # The `tenths` candidate under each curve in `OWNER_CURVES`, at launch's base and discounts.
        tenths = res["tenths_bps"]
        market = res["candidates"]["tenths"]["market"]
        res["curves"] = {}
        for curve in OWNER_CURVES:
            points = owner_curve(curve)
            res["curves"][curve] = {}
            for lag in (0.25, 3.0):
                y = owner_fx_market_year(year, round(tenths / ratio[m], 9), lag, ratio[m], open_share)
                r = carrot.best_responses(y, {}, market, toxicity.Z_TIERS[0][1], toxicity.MIN_FILLS, SIZE,
                                          lambda hold, tier, points=points: fee.d7(hold, fee.BASE, fee.LAUNCH_DISCOUNTS[tier], points))
                res["curves"][curve][f"{lag}s"] = max(r["keeper"]["per_day"], r["recycler"]["per_day"])
        out["markets"][m] = res
    (RESULTS / "owner_fx.json").write_text(json.dumps(out, indent=1, default=float))
    key = f"{fee.BASE}/{fee.LAUNCH_DISCOUNTS[3]}"
    for m, r in out["markets"].items():
        print(m, r["tenths_bps"], {n: {lag: (round(c["upper"][key][lag]), round(c["best"][key][lag]["per_day"])) for lag in ("0.25s", "3.0s")}
                                   for n, c in r["candidates"].items()})


# The profit fees that a pair's winning leg can pay. The leg stands for longer than the curve before its spell,
# so it pays the base less its tier's discount. A pair at 1% margin needs tier 2 or higher, so its best fee
# is tier 3's, with a discount of 20%. A pair at 2% margin needs tier 1, which has no discount. The fees are
# 10% or 15% less tier 3's 20% discount, which gives 0.08 and 0.12. Without a discount, they are 0.10 and 0.15.
OWNER_PAIR_FEES = (0.08, 0.10, 0.12, 0.15)


def _owner_unprice_job(args):
    """Returns the unpriced-spell rows of one sampled hour at one first-tier spread and one fee, tagged with the fee. `args` is the hour, the spread as a fraction of the mid, and the fee share."""
    from model import unprice as rogue_unprice

    from calib import unprice

    h, s1, fee_share = args
    saved = rogue_unprice.PROFIT_FEE
    rogue_unprice.PROFIT_FEE = fee_share
    try:
        return [dict(r, fee=fee_share) for r in unprice.hour_rows(h, s1)]
    finally:
        rogue_unprice.PROFIT_FEE = saved


def stage_owner_unprice(args):
    """Runs the unpriced-spell measure as `attacks` runs it, at each fee in `OWNER_PAIR_FEES`, and writes `owner_unprice.json`."""
    from calib.common import use

    use("rogue")
    from model.paths import load_hours
    from model.report import PAIR_NOTIONAL, Year, unprice_tables

    tiers = {r["symbol"]: r["tiers"][0]["bps"] / 1e4 for r in json.loads((RESULTS / "spreads.json").read_text())}
    hours = load_hours()
    rows = []
    with Pool(args.workers) as pool:
        for out in pool.imap_unordered(_owner_unprice_job, [(h, tiers[h.market], f) for h in hours for f in OWNER_PAIR_FEES], chunksize=2):
            rows += out
    rows.sort(key=lambda r: tuple(str(r[k]) for k in ("fee", "market", "hour", "kind", "margin", "spell_s", "trigger")))  # a fixed order makes the floating-point sums repeat exactly
    out = {"pair_notional": PAIR_NOTIONAL, "fees": {}}
    for f in OWNER_PAIR_FEES:
        mine = [r for r in rows if r["fee"] == f]
        table = [t for t in unprice_tables([r for r in mine if r["stratum"] != "stress"], Year())
                 if t["kind"] == "causal" and t["spell_s"] == 300 and t["trigger_bps_5s"] == 40]
        stress = {}
        for r in mine:
            if r["stratum"] == "stress" and r["kind"] == "causal" and r["spell_s"] == 300 and r["trigger"] == 0.004:
                stress[str(r["margin"])] = stress.get(str(r["margin"]), 0.0) + r["payoff"] * PAIR_NOTIONAL
        out["fees"][str(f)] = {"unprice": table, "stress_hours": stress}
        for t in table:
            print(f, t["markets"], t["margin"], round(t["usd_year"] / 365), round(t["usd_year_lo"] / 365), round(t["usd_year_hi"] / 365))
        print(f, "stress", {k: round(v) for k, v in stress.items()})
    (RESULTS / "owner_unprice.json").write_text(json.dumps(out, indent=1, default=float))


# The income runs, each as (name, flow, fee base, tier, churn holds). The headline run uses tier 3's fee at
# launch, with the lower bound on churn's fee, which is `"bound"`. The run `launch, central` is the only one
# that uses the central estimate of churn's fee, which is `"central"`. The other runs keep `"bound"`. They
# use a base of 12.5% or 15%, or no discount.
OWNER_INCOME = [(f"{flow}, {name}", flow, base, tier, holds) for flow in ("current", "target") for name, base, tier, holds in (
    ("launch, bound", 0.10, HONEST_TIER, "bound"),
    ("launch, central", 0.10, HONEST_TIER, "central"),
    ("base 12.5%, bound", 0.125, HONEST_TIER, "bound"),
    ("base 15%, bound", 0.15, HONEST_TIER, "bound"),
    ("no discount, bound", 0.10, 0, "bound"))]
OWNER_INCOME_FLOORS = slice(6, 9)  # the floors of the retained grid on either side of the $107M retained NAV in `retained.json`


def stage_owner_income(args):
    """Runs the retained-NAV simulation on the corrected income model, and writes `owner_income.json`.

    The stage finds the retained NAV and the operator's honest share at the launch values. Each fill's
    first-tier spread comes from `owner_first_tiers`. The fee is `accounting.HoldFee` on the engine's table
    `fee.D3_POINTS`, with the run's base and the tier's discount. The fee is charged on realised PnL after
    both fills' spreads. Churn's fee is charged over its holds (`research/cap-calibration/model/holdfee.py`).
    A run can resume, because a variant that
    `owner_income.json` already holds is kept. `args.only` limits the run to the variants whose name contains it.
    """
    derived, bars, flow, markets = cap_inputs()
    from calib import fee, target
    from model import accounting, expansion, retained, simulate

    n = len(markets.symbols)
    classes = expansion.asset_classes(derived)
    with (derived / "market_mix.csv").open() as fh:
        listed = {r["symbol"] for r in csv.DictReader(fh) if r["listed"] == "True"}
    with (derived / "papertrade_holding.csv").open() as fh:
        holding = list(csv.DictReader(fh))
    tiers = owner_first_tiers()
    flows = {"current": flow, "target": target.target_flow(flow, holding)}
    grid = retained.floor_grid(retained.GRID_LOW, retained.GRID_HIGH)[OWNER_INCOME_FLOORS]
    path = RESULTS / "owner_income.json"
    out = json.loads(path.read_text()) if path.exists() else {"spread_bps": tiers, "variants": {}}
    for name, flow_name, base, tier, holds in OWNER_INCOME:
        if name in out["variants"] or (args.only and args.only not in name):
            continue
        hold_fee = accounting.HoldFee(points=fee.D3_POINTS, base_bps=base * 1e4, discount=fee.LAUNCH_DISCOUNTS[tier])
        scenario = simulate.Scenario(seed=1, paths=args.paths, batch_paths=retained.batch_paths(n), churn_holds=holds,
                                     spread_bps=tuple(tiers[s] for s in markets.symbols), fee_schedule=hold_fee)
        rows = retained.run_variant(scenario, markets, bars, flows[flow_name], classes, listed, n, "baseline", args.paths, grid,
                                    retained.workers_for(n, args.workers))
        out["markets"] = n
        answer = retained.retained_nav(rows)
        row = answer["row"]
        out["variants"][name] = {"flow": flow_name, "paths": args.paths, "base": base, "tier": tier, "churn_holds": holds, "retained_nav": answer["retained_nav"],
                                 "row": row, "rows": rows, "operator_share_per_day": row["distributed_mean"] / 90 * 0.20 if row else None}
        path.write_text(json.dumps(out, indent=1, default=float))
        print(name, answer["retained_nav"], row and {k: round(row[k]) for k in row if k.endswith("_mean")}, flush=True)


def stage_owner_report(args):
    """Writes `owner_values.md` and `owner_criterion.json`, and prints the first 2,000 characters of the report."""
    from calib import owner_report

    print(owner_report.write(RESULTS)[:2000])


def stage_floors(args):
    """Sets each launch market's markout-spread floor (`calib/floors.py`), and writes `markout_floors.json`, `markout_floors.toml` and `markout_floors.md`.

    The floor comes from the market's year's markout spread. The stage measures that spread on the crypto
    grids and scales it from the hourly bars for the other markets. It also finds the share of honest accounts
    whose score reaches each tier at the floor, in the trailing case and in the at-the-floor case. It repeats
    that for each share of the year's markout spread in `floors.FLOOR_SHARES`, and it finds the latency
    strategy's edge at each of those floors, for the crypto markets.
    """
    import numpy as np

    from calib import floors, toxicity, volatility
    from calib.common import use

    use("rogue")
    from model.paths import load_hours, population

    measured = {m: r["sigma_bps"] for m, r in json.loads((RESULTS / "toxicity.json").read_text())["markets"].items()}
    sigma = volatility.hourly_sigma()
    ratios = floors.rho(measured, sigma)
    ratio = float(np.mean(list(ratios.values())))
    # The honest markouts are in units of their hour's own markout spread. They are pooled over all the crypto
    # hours by stratum weight. The `toxicity` stage draws random markouts of each hour in the same way, but
    # pools them for each market.
    pop = population()
    hours = [h for h in load_hours() if h.stratum != "stress"]
    counts = {}
    for h in hours:
        counts[(h.market, h.stratum)] = counts.get((h.market, h.stratum), 0) + 1
    zs, ws = [], []
    attack = {}  # for each crypto market, a list of (stratum weight, hour's markout spread, latency fills' markouts), as the `toxicity` stage builds it
    tiers = {r["symbol"]: r["tiers"][0]["bps"] / 1e4 for r in json.loads((RESULTS / "spreads.json").read_text())}
    for h in hours:
        rng = np.random.default_rng([h.hour, 699])
        span = h.analysis
        length = span.stop - span.start
        s = toxicity.hour_sigma(h.x, h.step_s, span.start, length)
        if s <= 0:
            continue
        mk = toxicity.random_markouts(h.x, h.step_s, span.start, length, rng)
        strata, _ = pop[h.market]
        weight = strata[h.stratum] / counts[(h.market, h.stratum)]
        zs.append(mk / s)
        ws.append(np.full(len(mk), weight / len(mk)))
        k, lag = h.steps(toxicity.HORIZON_S), h.steps(0.25)
        t = np.arange(span.start, span.stop - k, h.steps(0.25))
        known = h.x[t] - h.x[t - lag]
        sel = np.abs(known) >= 2 * tiers[h.market]
        attack.setdefault(h.market, []).append((weight, s, np.sign(known[sel]) * (h.x[t[sel] + k] - h.x[t[sel] - lag])))
    rng = np.random.default_rng(699)
    w = np.concatenate(ws)
    z0 = rng.choice(np.concatenate(zs), size=400_000, p=w / w.sum())
    rows = []
    for spec in genesis_markets_cached():
        m = spec["symbol"]
        own = ratios.get(m, ratio)
        year = measured[m] if m in measured else floors.year_spread_bps(sigma[m], own)
        floor = floors.floor_bps(year)
        reach = {case: floors.honest_reach(z0, f, rng) for case, f in floors.scales(sigma[m], own, floor).items()}
        sweep = {}
        for share in floors.FLOOR_SHARES:
            f = floors.floor_bps(year, share)
            sweep[str(share)] = {"floor_bps": f, "reach_1000": {c: floors.honest_reach(z0, x, rng, windows=(1000,))["1000"]
                                                               for c, x in floors.scales(sigma[m], own, f).items()}}
            if m in attack:
                sweep[str(share)]["latency"] = floors.latency_edge(attack[m], f / 1e4)
        rows.append({"symbol": m, "asset_class": spec["asset_class"], "source": "measured" if m in measured else "scaled",
                     "year_bps": year, "floor_bps": floor, "open_hours": int(len(sigma[m])), "reach": reach, "sweep": sweep})
        print(m, round(year, 3), floor, {c: r["1000"]["4.0"] for c, r in reach.items()}, flush=True)
    z0_kurtosis = float(((z0 - z0.mean()) ** 4).mean() / z0.var() ** 2)
    out = {"floor_share": floors.FLOOR_SHARE, "rho_5s": ratio, "rho_by_market": ratios, "honest_z_sd": float(z0.std()),
           "honest_z_kurtosis": z0_kurtosis, "markets": rows}
    (RESULTS / "markout_floors.json").write_text(json.dumps(out, indent=1, default=float))
    (RESULTS / "markout_floors.toml").write_text(floors.toml_lines(rows))
    (RESULTS / "markout_floors.md").write_text(floors.report(out))
    print("rho", {k: round(v, 3) for k, v in ratios.items()}, "mean", round(ratio, 3))


def stage_order_limits(args):
    """Values the resting-order limits by tier, and writes `order_limits.json` and `order_limits.md`.

    The stage finds what each limit is worth against wallet recycling, and what resting orders cost the
    sequencer (`calib/order_limits.py`). The worth is the latency strategy's result from recycling, at the launch
    fee. The launch fee is 100% up to a hold of 1 s and 10% at 15 minutes. The cost comes from the output of
    `crates/node/src/sequencer/resting_bench.rs`, which is recorded in `results/resting_bench.txt`.
    """
    from calib import carrot, fee, order_limits, toxicity

    schedule = fee.family(1.0, 900.0, 1.0)
    markets = crypto_markets()
    worth = {}
    for lag in (0.25, 3.0):
        for m in CRYPTO:
            r = carrot.best_responses(latency_market_year(lag, m), schedule, markets[m], toxicity.Z_TIERS[0][1], toxicity.MIN_FILLS, SIZE)
            worth[f"{m}@{lag}s"] = {"keeper_per_day": r["keeper"]["per_day"], "recycler_per_day": r["recycler"]["per_day"],
                                    "recycler_hold_s": r["recycler"].get("hold_s"), **r.get("at_recycler_best", {}),
                                    "resting_orders_per_day": 0.0}
    bench = order_limits.parse_bench((RESULTS / "resting_bench.txt").read_text())
    base, slope = order_limits.per_order_us(bench)
    within = order_limits.orders_within(base, slope)
    away = order_limits.parse_bench((RESULTS / "resting_bench.txt").read_text(), order_limits.AWAY)
    cost = {"bench": bench, "away": away, "base_us": base, "per_order_us": slope, "orders_within_median_budget": within,
            "tiers": [{"limit": n, "wallets_to_fill_budget": within / n,
                       "price_stamp_every_account_at_limit_us": base + slope * order_limits.ACCOUNTS * n}
                      for n in order_limits.TIER_LIMITS]}
    out = {"worth": worth, "cost": cost}
    (RESULTS / "order_limits.json").write_text(json.dumps(out, indent=1, default=float))
    (RESULTS / "order_limits.md").write_text(order_limits.report(out))
    print(f"base {base:.0f} us, {slope:.3f} us an order, {within:,.0f} orders within the median budget")
    for k, v in worth.items():
        print(k, round(v["recycler_per_day"]), {x: round(v[x]) for x in ("gain_per_day", "forfeited_per_day") if x in v})


def genesis_markets_cached():
    """Returns the markets of the production genesis, as `calib.common.genesis_markets` does."""
    from calib.common import genesis_markets

    return genesis_markets()


def main():
    """Parses the command line and runs the stage that it names."""
    parser = argparse.ArgumentParser()
    parser.add_argument("stage", choices=["spreads", "latency", "scaled", "fee", "frontier", "fx_tiers", "per_market", "gaps", "attacks", "toxicity", "carrot", "retained", "report",
                                          "owner_fee", "owner_latency", "owner_fx", "owner_unprice", "owner_income", "owner_report", "floors", "order_limits"])
    parser.add_argument("--workers", type=int, default=3)
    parser.add_argument("--paths", type=int, default=1000)
    parser.add_argument("--only", default=None, help="owner_income: run only the variants whose name contains this")
    args = parser.parse_args()
    RESULTS.mkdir(exist_ok=True)
    globals()[f"stage_{args.stage}"](args)


if __name__ == "__main__":
    main()

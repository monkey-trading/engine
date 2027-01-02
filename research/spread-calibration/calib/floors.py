"""Proposes each launch market's markout-spread floor, and measures how often an honest account reaches a tier at it.

The toxicity score divides each fill's 5 s markout by its market's markout spread. A market's markout
spread is the root mean square of the index's 5 s changes over the trailing hour, and it is never below
the market's floor. The floor is the full year's markout spread. The study measured the year's markout
spread on the trade grids of BTC-USD, ETH-USD and SOL-USD. The other markets have hourly bars only, so
their year's markout spread is scaled from the bars, as `calib/volatility.py` scales the lag move. A
Brownian path with each open hour's Parkinson volatility `sigma` moves `sigma * sqrt(5 / 3600)` in
root mean square over 5 s. `rho` gives, for each crypto market, the ratio of its measured year's markout
spread to that scaling of its own bars, and `run.py` stores their mean as `rho_5s`. The ratio is crypto's.
Applying it to FX, indices, commodities and shares is an assumption.

The floor matters in two cases:
- **trailing**: a fill's markout is scored in units of its hour's markout spread, or of the floor when
  that is lower. A quiet hour therefore cannot inflate scores past the floor.
- **at the floor**: every markout is scored in units of the floor. This is the case in which the host
  holds the index still for the trailing hour and then releases it. Fills then see ordinary moves
  against a denominator that the held hour pushed down to the floor. The case is an upper bound on what
  holding the index can do.

An honest account's markouts are the random fills of the crypto hours, in units of each hour's own
markout spread. Their shape has fat tails, with a kurtosis of 9 to 17. The module rescales them for each
case. The trailing case multiplies them by `sigma_h / max(sigma_h, floor)`. The at-the-floor case
multiplies them by `sigma_h / floor`. Here `sigma_h` is each open hour's scaled markout spread, and the
fills are spread evenly over the open hours. `toxicity.honest_reach` then gives the share of edgeless
accounts whose score reaches each tier within a window of fills.

This module does not measure the year's markout spread of the crypto markets. `run.py` reads it from
`results/toxicity.json`.
"""

import numpy as np

from calib import toxicity

FLOOR_SHARE = 1.0  # the floor as a share of the year's markout spread
FLOOR_SHARES = (0.5, 0.75, 1.0, 1.5)  # the floors of the sweep, which shows what each floor gives honest accounts and costs the stick
HORIZON_S = toxicity.HORIZON_S
FILL_WINDOWS = (50, 200, 1000)


def brownian_rms(sigma_hour, horizon_s: float = HORIZON_S):
    """Returns the root mean square move over `horizon_s` of a Brownian path with hourly volatility `sigma_hour`."""
    return np.asarray(sigma_hour) * np.sqrt(horizon_s / 3600)


def year_rms(sigma_hours: np.ndarray) -> float:
    """Returns the root mean square of the hours' volatilities, which is the value that a year's markout spread scales from."""
    return float(np.sqrt(np.mean(np.square(sigma_hours))))


def rho(measured_bps: dict[str, float], sigma: dict[str, np.ndarray]) -> dict[str, float]:
    """Returns, for each measured market, its year's markout spread divided by the Brownian scaling of its bars.

    `measured_bps` gives each market's measured year's markout spread in basis points. `sigma` gives each
    market's hourly volatilities.
    """
    return {m: v / 1e4 / brownian_rms(year_rms(sigma[m])) for m, v in measured_bps.items()}


def year_spread_bps(sigma_hours: np.ndarray, ratio: float) -> float:
    """Returns a market's year's markout spread in basis points, scaled from its open hours' volatilities by `ratio`."""
    return float(ratio * brownian_rms(year_rms(sigma_hours)) * 1e4)


def floor_bps(year_bps: float, share: float = FLOOR_SHARE) -> float:
    """Returns the floor in basis points, which is `share` of the year's markout spread rounded up to the hundredth of a basis point."""
    return float(np.ceil(share * year_bps * 100 - 1e-9) / 100)


def scales(sigma_hours: np.ndarray, ratio: float, floor: float) -> dict[str, np.ndarray]:
    """Returns, for each open hour, the factor that multiplies an honest markout in its own hour's units.

    The factor is `sigma_h / max(sigma_h, floor)` in the `trailing` case and `sigma_h / floor` in the
    `at_floor` case. `floor` is in basis points, and `sigma_h` is the hour's scaled markout spread in
    basis points.
    """
    s = ratio * brownian_rms(sigma_hours) * 1e4
    return {"trailing": s / np.maximum(s, floor), "at_floor": s / floor}


def honest_reach(z0: np.ndarray, factor: np.ndarray, rng, accounts: int = 4000, draws: int = 200_000, windows=FILL_WINDOWS) -> dict:
    """Returns the share of edgeless accounts whose score reaches each tier within each of `windows` fills.

    The function draws `draws` markouts. Each markout is a random element of `z0`, which is in units of
    its own hour, multiplied by a random element of `factor`, which is an open hour's rescaling. The accounts
    then draw their markouts from those.
    """
    z = rng.choice(z0, size=draws) * rng.choice(factor, size=draws)
    return {str(n): toxicity.honest_reach(z, n, rng, accounts=accounts) for n in windows}


def latency_edge(hours: list[tuple], floor: float) -> dict:
    """Returns the latency strategy's mean edge for each fill in score units, and the fills it takes to reach tier 1.

    Each hour's markout spread is floored at `floor`, in log terms. Each fill is weighted as `toxicity`
    weights its fills. `hours` holds a weight, a markout spread and the markouts of each hour. The result
    shows what a higher floor costs the stick in quiet hours.
    """
    z = np.concatenate([a / max(s, floor) for _, s, a in hours])
    w = np.concatenate([np.full(len(a), wt) for wt, _, a in hours])
    edge = float((z * w).sum() / w.sum())
    return {"edge_z": edge, "fills_to_tier_1": toxicity.fills_to_tier(edge, toxicity.Z_TIERS[0][0])}


def toml_lines(rows: list[dict]) -> str:
    """Returns two lines for each market, as the genesis would carry them.

    The first line is a comment that names the market, the source of its year's markout spread and that
    spread. The second line is the `markout_floor_bps` setting.

    The floor is a string that holds a decimal number of basis points with two decimal places, such as `"1.25"`. The genesis writes its `Fixed` values in this form.
    """
    return "\n".join(f'# {r["symbol"]} ({r["source"]}, year {r["year_bps"]:.2f} bps)\nmarkout_floor_bps = "{r["floor_bps"]:.2f}"'
                     for r in rows) + "\n"


def report(out: dict) -> str:
    """Returns the text of `results/markout_floors.md`, built from `out`, which holds the results of the `floors` stage."""
    from calib.report import pct, table

    rows = out["markets"]
    lines = ["# Markout-spread floors for every launch market (#699)", "",
             "Generated by `python -I run.py floors`. The floor is the year's markout spread (#614, 2026-11-13), the root mean "
             "square of the index's 5 s changes over the open hours: measured on the trade grids of BTC-USD, ETH-USD and "
             f"SOL-USD, and scaled from the hourly bars elsewhere by the crypto markets' ratio of measured to Brownian-scaled "
             f"markout spread, {out['rho_5s']:.3f} ("
             + ", ".join(f"{m} {v:.3f}" for m, v in out["rho_by_market"].items()) + "). Honest accounts' markouts are the "
             f"crypto hours' random fills in their hour's units (standard deviation {out['honest_z_sd']:.2f}, kurtosis "
             f"{out['honest_z_kurtosis']:.0f}). Reach is the share of 4,000 edgeless accounts whose score reaches tier 1 (a score "
             "of 4) or tier 2 (8) within 1,000 fills: trailing, each markout in its hour's units or the floor's when the hour "
             "is quieter; at the floor, every markout in the floor's units, the most holding the index still can do.", ""]
    body = [[r["symbol"], r["asset_class"], r["source"], f"{r['year_bps']:.2f}", f"{r['floor_bps']:.2f}",
             pct(r["reach"]["trailing"]["1000"]["4.0"], 2), pct(r["reach"]["trailing"]["1000"]["8.0"], 2),
             pct(r["reach"]["at_floor"]["1000"]["4.0"], 1), pct(r["reach"]["at_floor"]["1000"]["8.0"], 2)] for r in rows]
    lines += table(["Market", "Class", "Spread", "Year's markout spread, bps", "Floor, bps", "Tier 1, trailing", "Tier 2, trailing",
                    "Tier 1, at the floor", "Tier 2, at the floor"], body)
    lines += ["## Other floors", "",
              "The same measures with the floor at other shares of the year's markout spread (#623 proposed half): honest "
              f"accounts reaching tier 1 within 1,000 fills, across the {len(rows)} markets (median and worst), and on the "
              "crypto markets the latency trader's edge a fill in score units (an honest node's 0.25 s lead, moves past twice "
              "the first tier) and the fills it takes to tier 1.", ""]
    body = []
    for share in FLOOR_SHARES:
        k = str(share)
        trailing = [r["sweep"][k]["reach_1000"]["trailing"]["4.0"] for r in rows]
        at = [r["sweep"][k]["reach_1000"]["at_floor"]["4.0"] for r in rows]
        lat = [r["sweep"][k]["latency"] for r in rows if "latency" in r["sweep"][k]]
        body.append([f"{share:g}", pct(float(np.median(trailing)), 2), pct(max(trailing), 2), pct(float(np.median(at)), 1), pct(max(at), 1),
                     ", ".join(f"{x['edge_z']:.2f}" for x in lat), ", ".join(f"{x['fills_to_tier_1']:.0f}" for x in lat)])
    lines += table(["Share of the year", "Tier 1 trailing, median", "worst", "Tier 1 at the floor, median", "worst",
                    "Latency edge a fill (BTC, ETH, SOL)", "Fills to tier 1"], body)
    return "\n".join(lines).rstrip() + "\n"

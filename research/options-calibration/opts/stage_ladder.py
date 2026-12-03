"""The `ladder` stage: strike spacing and length for each expiry."""

import json
import math

import numpy as np

from opts import binary as B
from opts import io
from opts import quote as Q
from opts.common import CURRENCIES, RESULTS
from opts.house import ncdf
from opts.stage_bounds import read_csv, write_csv

LIFE_H = {"hourly": 1.0, "daily": 24.0, "weekly": 168.0}
PER_YEAR = {"hourly": 8760, "daily": 365, "weekly": 52}
ALPHAS = (0.25, 0.5, 0.75, 1.0)  # rung spacing in standard deviations of the bet's life
HALF_WIDTHS = (1.5, 2.0, 2.5, 3.0)  # ladder half-length in the same


def rungs_each_side(half_width_sd, step, spot, sd):
    """Rungs on each side of the multiple of `step` at or under the index that cover `half_width_sd` standard deviations of the log
    return (`sd` one deviation) at this spacing from wherever in a step the index lies: the distance of the upper strike in steps
    and one more, since the index is up to a step above its rung."""
    return max(1, math.ceil(spot * math.expm1(half_width_sd * sd) / step - 1e-9)) + 1


def covered_sd(n, step, spot, sd):
    """Standard deviations of the log return the upper end of such a ladder reaches at the least, with the index at the top of its step."""
    return math.log1p((n - 1) * step / spot) / sd


def weekly_step(step, daily_step):
    """The weekly step as the whole number of daily steps nearest it in log distance, as `round_step` measures it (at least one; a tie
    takes the larger), so that every weekly strike is a fixed distance from the daily grid once the weekly grid is shifted by part of a
    daily rung."""
    lo = max(1, math.floor(step / daily_step + 1e-9))
    return daily_step * min((lo, lo + 1), key=lambda k: (abs(math.log(step / (k * daily_step))), -k))


def ladder_step(kind, alpha, sd, spot, daily_step=None):
    """The strike step in dollars of a bet of `kind` whose life has a deviation `sd` (a fraction of the index) at the index `spot`: the
    round number nearest `alpha` of it, and for a weekly bet the whole number of daily steps nearest that (`daily_step` is the
    daily step the week's days are held at)."""
    step = B.round_step(alpha * sd * spot)
    return weekly_step(step, daily_step) if kind == "weekly" else step


def price_step_at_the_money(alpha_eff):
    """The yes price's drop from the rung just below the index to the one just above, for a flat smile."""
    return float(ncdf(alpha_eff / 2.0) - ncdf(-alpha_eff / 2.0))


def outside_share(z, k):
    """Share of outcomes beyond +-k standard deviations of the quoted volatility, either side."""
    z = np.asarray(z, float)
    return float(np.mean(np.abs(z) >= k))


def slope_prices(atm, skew, curv, life_h, zs):
    """The yes price on the smile and on a flat one at strikes `zs` standard deviations from the index (negative: below it)."""
    t = life_h / 8760.0
    k = np.exp(np.asarray(zs, float) * atm / 100.0 * math.sqrt(t))
    flat = B.price(1.0, k, atm, 0.0, 0.0, t, median=True)
    # the smile's own slope and level move the price by what it does on the risk-neutral price: added to the flat one's median price
    return np.clip(flat + (B.price(1.0, k, atm, skew, curv, t) - B.price(1.0, k, atm, 0.0, 0.0, t)), 0.0, 1.0), flat


def slope_effect(atm, skew, curv, life_h, zs):
    """The yes price on the smile less the price on a flat one: what the smile's slope and curvature add to a binary."""
    smile, flat = slope_prices(atm, skew, curv, life_h, zs)
    return smile - flat


def history_price(tails, z):
    """The share of history that finished at or above a strike `z` standard deviations from the index: the up table above
    the index, one less the down table below it. `tails` is a horizon's rows of jump_tails; None where `z` is not on its grid."""
    row = [r for r in tails if abs(r["k"] - abs(z)) < 1e-9]
    if not row:
        return None
    return row[0]["up"] if z >= 0 else 1.0 - row[0]["down"]


def last_price(cur):
    ts, _, _, close = io.index_minutes(f"{cur}-USD")
    return float(close[-1])


def reference_spot(cur, given=None):
    """The index the ladder, window and ceilings are derived at: the one given (`run.py ladder --spot BTC=105000`) or else the
    last candle of the data, which is the cap study's last bar and does not follow the price."""
    given = given or {}
    if cur in given:
        if not given[cur] > 0:
            raise ValueError(f"spot for {cur} must be positive")
        return float(given[cur])
    return last_price(cur)


def parse_spots(items):
    """`["BTC=105000", "ETH=3100"]` as {"BTC": 105000.0, "ETH": 3100.0}."""
    out = {}
    for it in items or []:
        cur, _, v = it.partition("=")
        if cur not in CURRENCIES or not v:
            raise ValueError(f"expected CUR=PRICE with CUR one of {CURRENCIES}, got {it!r}")
        out[cur] = float(v)
    return out


def dvol_regimes(cur, days=730):
    _, _, close = io.dvol(cur, 3600)
    x = close[-24 * days:]
    return {"q10": float(np.quantile(x, 0.1)), "q50": float(np.quantile(x, 0.5)), "q90": float(np.quantile(x, 0.9))}


def listing_levels(cur, short, kind, days=730):
    """The level a bet of `kind` is quoted at when it is listed, in volatility points, hour by hour over the last `days`: the index times
    the kind's ratio, and for an hourly bet the factor of the hour it is struck in, as the quote has them."""
    _, _, close = io.dvol(cur, 3600)
    return (Q.levels_at(cur, short, "hourly", 1.0) if kind == "hourly" else close * short["ratios"][kind])[-24 * days:]


def level_quantiles(cur, short, kind, days=730):
    """The 10th, 50th and 90th percentile of the level a bet of `kind` is quoted at when it is listed, in volatility points."""
    x = listing_levels(cur, short, kind, days)
    return {"q10": float(np.quantile(x, 0.1)), "q50": float(np.quantile(x, 0.5)), "q90": float(np.quantile(x, 0.9))}


LEVELS_ABOVE_Q10 = tuple(q / 100 for q in range(10, 101))  # the quantiles, in 1% steps, of the listing level from the 10th up


def level_deviations(cur, short, kind, days=730):
    """The deviation of a bet of `kind`'s life (a fraction of the index) at each of `LEVELS_ABOVE_Q10` of the listing level over the last
    `days`, in order: the levels the protections must hold on, `level_quantiles` having three of them."""
    x = listing_levels(cur, short, kind, days)
    return [float(np.quantile(x, q)) / 100.0 * math.sqrt(LIFE_H[kind] / 8760.0) for q in LEVELS_ABOVE_Q10]


def run(derived, spots=None):
    short = json.loads((RESULTS / "short.json").read_text())
    rows, slope_rows, out = [], [], {}
    shapes = {(r["currency"], r["kind"]): r for r in read_csv(RESULTS / "short_shape_by_kind.csv")}
    tails = read_csv(RESULTS / "jump_tails.csv")
    for cur in CURRENCIES:
        spot = reference_spot(cur, spots)
        reg = dvol_regimes(cur)
        out[cur] = {"spot": spot, "spot_given": bool(spots and cur in spots), "dvol": reg, "kinds": {}}
        daily_steps = {}
        for kind, life in LIFE_H.items():
            z = np.load(derived / f"z_{cur}_{kind}.npy")
            for lab, atm in level_quantiles(cur, short[cur], kind).items():
                sd = atm / 100.0 * math.sqrt(life / 8760.0)
                for a in ALPHAS:
                    step = ladder_step(kind, a, sd, spot, daily_steps.get((lab, a)))  # a weekly step is a whole multiple of the daily step
                    if kind == "daily":
                        daily_steps[(lab, a)] = step
                    a_eff = step / (sd * spot)
                    for hw in HALF_WIDTHS:
                        n = rungs_each_side(hw, step, spot, sd)
                        cover = covered_sd(n, step, spot, sd)
                        rows.append({"currency": cur, "kind": kind, "vol_regime": lab, "atm_pts": atm, "sd_bps": sd * 1e4, "alpha": a,
                                     "step_usd": step, "alpha_eff": a_eff, "half_width_sd": hw, "rungs_each_side": n,
                                     "rungs": 2 * n + 1, "covers_sd": cover, "price_step_at_the_money": price_step_at_the_money(a_eff),
                                     "outside_share": outside_share(z, cover), "series_per_year": (2 * n + 1) * PER_YEAR[kind]})
            sh = shapes[(cur, kind)]
            kappa = short[cur]["core_over_implied"][kind]  # the shape was measured on the implied level; the quote is the core's
            atm = level_quantiles(cur, short[cur], kind)["q50"]
            zs = [-3.0, -2.0, -1.0, -0.5, 0.5, 1.0, 2.0, 3.0]
            smile, flat = slope_prices(atm, sh["skew"] * kappa, sh["curv"] * kappa, life, zs)
            for i, (z, a_, f_) in enumerate(zip(zs, smile, flat)):
                slope_rows.append({"currency": cur, "kind": kind, "strike_sd": z, "flat_price": float(f_), "smile_price": float(a_),
                                   "smile_price_falls_with_strike": bool(i == 0 or a_ <= smile[i - 1] + 1e-12),  # False: the fitted quadratic is past where it can be a price
                                   "history_price": history_price([r for r in tails if r["currency"] == cur and r["horizon"] == kind], z)})
            out[cur]["kinds"][kind] = {"sd_bps_median": 1e4 * atm / 100.0 * math.sqrt(life / 8760.0)}
    write_csv(RESULTS / "ladder.csv", rows)
    write_csv(RESULTS / "smile_slope.csv", slope_rows)
    (RESULTS / "ladder.json").write_text(json.dumps(out, indent=1))
    return rows

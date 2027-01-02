"""This module is the `ladder` stage. It derives the strike spacing and the length of the ladder for each expiry.

For each currency and kind of expiry, the stage tries several rung spacings and ladder lengths at three levels of
volatility. It measures how many rungs each needs, how much of history falls beyond the ladder, and how much the
smile's slope changes a binary's price. It writes `ladder.csv`, `smile_slope.csv` and `ladder.json` into `results/`.

This module does not choose the spacing or the length. The proposal fixes them at `ALPHA` and `HALF_WIDTH_SD` in
`opts.stage_binrules`. It also does not price a bet. `opts.binary` does that.
"""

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
# The rung spacings tried, in standard deviations of the bet's life.
ALPHAS = (0.25, 0.5, 0.75, 1.0)
# The ladder half-lengths tried, in standard deviations of the bet's life.
HALF_WIDTHS = (1.5, 2.0, 2.5, 3.0)


def rungs_each_side(half_width_sd, step, spot, sd):
    """Returns the number of rungs on each side of the multiple of `step` at or under the index.

    The rungs cover `half_width_sd` standard deviations of the log return, where `sd` is one deviation. They do so at
    this spacing from wherever in a step the index lies. The number is the distance of the upper strike in steps, and
    one more, because the index is up to a step above its rung.
    """
    return max(1, math.ceil(spot * math.expm1(half_width_sd * sd) / step - 1e-9)) + 1


def covered_sd(n, step, spot, sd):
    """Returns the standard deviations of the log return that the upper end of such a ladder reaches at the least.

    The least is with the index at the top of its step.
    """
    return math.log1p((n - 1) * step / spot) / sd


def weekly_step(step, daily_step):
    """Returns the weekly step, as the whole number of daily steps that is nearest `step` in log distance.

    Distance is measured as `round_step` measures it. The number is at least one, and a tie takes the larger. Every
    weekly strike is then a fixed distance from the daily grid once the weekly grid is shifted by part of a daily rung.
    """
    lo = max(1, math.floor(step / daily_step + 1e-9))
    return daily_step * min((lo, lo + 1), key=lambda k: (abs(math.log(step / (k * daily_step))), -k))


def ladder_step(kind, alpha, sd, spot, daily_step=None):
    """Returns the strike step in dollars of a bet of `kind`.

    The argument `sd` is the deviation of the bet's life, as a fraction of the index `spot`. The step is the round
    number nearest `alpha` of the deviation. For a weekly bet, it is then the whole number of daily steps nearest that
    step, where `daily_step` is the daily step that the week's days are held at.
    """
    step = B.round_step(alpha * sd * spot)
    return weekly_step(step, daily_step) if kind == "weekly" else step


def price_step_at_the_money(alpha_eff):
    """Returns the yes price's drop from the rung just below the index to the one just above, for a flat smile.

    The index is midway between the rungs, which are `alpha_eff` standard deviations apart.
    """
    return float(ncdf(alpha_eff / 2.0) - ncdf(-alpha_eff / 2.0))


def outside_share(z, k):
    """Returns the share of outcomes beyond plus or minus `k` standard deviations.

    The deviations are of the quoted volatility, and both sides count.
    """
    z = np.asarray(z, float)
    return float(np.mean(np.abs(z) >= k))


def slope_prices(atm, skew, curv, life_h, zs):
    """Returns the yes price on the smile, and on a flat smile, at the strikes `zs` standard deviations from the index.

    A negative value in `zs` is a strike below the index. The function returns the two arrays as a pair.
    """
    t = life_h / 8760.0
    k = np.exp(np.asarray(zs, float) * atm / 100.0 * math.sqrt(t))
    flat = B.price(1.0, k, atm, 0.0, 0.0, t, median=True)
    # The flat price is the median price. The smile adds to it what its own slope and level change the risk-neutral
    # price by.
    return np.clip(flat + (B.price(1.0, k, atm, skew, curv, t) - B.price(1.0, k, atm, 0.0, 0.0, t)), 0.0, 1.0), flat


def slope_effect(atm, skew, curv, life_h, zs):
    """Returns the yes price on the smile less the price on a flat one, which is what the smile's slope and curvature
    add to a binary.
    """
    smile, flat = slope_prices(atm, skew, curv, life_h, zs)
    return smile - flat


def history_price(tails, z):
    """Returns the share of history that finished at or above a strike `z` standard deviations from the index.

    Above the index, it is the up table. Below the index, it is one less the down table. The argument `tails` is a
    horizon's rows of `jump_tails`. The function returns `None` where `z` is not on the table's grid.
    """
    row = [r for r in tails if abs(r["k"] - abs(z)) < 1e-9]
    if not row:
        return None
    return row[0]["up"] if z >= 0 else 1.0 - row[0]["down"]


def last_price(cur):
    """Returns the last close in the index's one-minute candles of the currency."""
    ts, _, _, close = io.index_minutes(f"{cur}-USD")
    return float(close[-1])


def reference_spot(cur, given=None):
    """Returns the index that the ladder, the window and the ceilings are derived at.

    It is the price given, as in `run.py ladder --spot BTC=105000`, or else the last candle of the data. The last candle
    is the cap study's last bar, and it does not follow the price. The function raises `ValueError` for a price that is
    not positive.
    """
    given = given or {}
    if cur in given:
        if not given[cur] > 0:
            raise ValueError(f"spot for {cur} must be positive")
        return float(given[cur])
    return last_price(cur)


def parse_spots(items):
    """Returns `["BTC=105000", "ETH=3100"]` as `{"BTC": 105000.0, "ETH": 3100.0}`.

    The function raises `ValueError` for an item that is not `CUR=PRICE` with a known currency.
    """
    out = {}
    for it in items or []:
        cur, _, v = it.partition("=")
        if cur not in CURRENCIES or not v:
            raise ValueError(f"expected CUR=PRICE with CUR one of {CURRENCIES}, got {it!r}")
        out[cur] = float(v)
    return out


def dvol_regimes(cur, days=730):
    """Returns the 10th, 50th and 90th percentiles of the volatility index over the last `days` days."""
    _, _, close = io.dvol(cur, 3600)
    x = close[-24 * days:]
    return {"q10": float(np.quantile(x, 0.1)), "q50": float(np.quantile(x, 0.5)), "q90": float(np.quantile(x, 0.9))}


def listing_levels(cur, short, kind, days=730):
    """Returns the level of a bet of `kind` at its listing, in volatility points, for each hour of the last `days` days.

    The level is the index times the kind's ratio. For an hourly bet, it is also times the factor of the hour that the
    bet is struck in, as the quote has them.
    """
    _, _, close = io.dvol(cur, 3600)
    return (Q.levels_at(cur, short, "hourly", 1.0) if kind == "hourly" else close * short["ratios"][kind])[-24 * days:]


def level_quantiles(cur, short, kind, days=730):
    """Returns the 10th, 50th and 90th percentiles of a bet's listing level.

    The level is the one that a bet of `kind` is quoted at when it is listed, in volatility points.
    """
    x = listing_levels(cur, short, kind, days)
    return {"q10": float(np.quantile(x, 0.1)), "q50": float(np.quantile(x, 0.5)), "q90": float(np.quantile(x, 0.9))}


# The quantiles of the listing level from the 10th up, in steps of 1%.
LEVELS_ABOVE_Q10 = tuple(q / 100 for q in range(10, 101))


def level_deviations(cur, short, kind, days=730):
    """Returns the deviation of the life of a bet of `kind`, as a fraction of the index, at each quantile in
    `LEVELS_ABOVE_Q10`.

    The quantiles are of the listing level over the last `days` days, and the list is in the order of
    `LEVELS_ABOVE_Q10`. The `binrules` stage reads the smallest strike step over these levels. `level_quantiles` gives
    three of the levels.
    """
    x = listing_levels(cur, short, kind, days)
    return [float(np.quantile(x, q)) / 100.0 * math.sqrt(LIFE_H[kind] / 8760.0) for q in LEVELS_ABOVE_Q10]


def run(derived, spots=None):
    """Derives the ladder tables for each currency and kind, writes them and `ladder.json`, and returns the rows.

    The argument `spots` maps a currency to the index to derive the ladder at, as `parse_spots` returns it.
    """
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
                    step = ladder_step(kind, a, sd, spot, daily_steps.get((lab, a)))  # A weekly step is a whole multiple of the daily step.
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
            kappa = short[cur]["core_over_implied"][kind]  # The shape was measured on the implied level, and the quote is the core's.
            atm = level_quantiles(cur, short[cur], kind)["q50"]
            zs = [-3.0, -2.0, -1.0, -0.5, 0.5, 1.0, 2.0, 3.0]
            smile, flat = slope_prices(atm, sh["skew"] * kappa, sh["curv"] * kappa, life, zs)
            for i, (z, a_, f_) in enumerate(zip(zs, smile, flat)):
                slope_rows.append({"currency": cur, "kind": kind, "strike_sd": z, "flat_price": float(f_), "smile_price": float(a_),
                                   "smile_price_falls_with_strike": bool(i == 0 or a_ <= smile[i - 1] + 1e-12),  # It is false where the fitted quadratic is past where it can be a price.
                                   "history_price": history_price([r for r in tails if r["currency"] == cur and r["horizon"] == kind], z)})
            out[cur]["kinds"][kind] = {"sd_bps_median": 1e4 * atm / 100.0 * math.sqrt(life / 8760.0)}
    write_csv(RESULTS / "ladder.csv", rows)
    write_csv(RESULTS / "smile_slope.csv", slope_rows)
    (RESULTS / "ladder.json").write_text(json.dumps(out, indent=1))
    return rows

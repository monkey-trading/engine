"""This module is the `binrules` stage. It chooses the window, the cut-off, the base spread and the payout ceiling of
each expiry.

The stage works for each currency and each kind of expiry, which is hourly, daily or weekly. It reads the results of the
`shortvol`, `ladder` and `window` stages. It writes `binary_rules.json` and the tables `binary_rules.csv`,
`binary_window_tradeoff.csv`, `binary_cutoff.csv`, `binary_refusal.csv` and `binary_reach.csv` into `results/`.

This module does not hold the rules that pick a window, a cut-off or a spread. `opts.binproposal` does. It also does
not measure the settlement average or the books. `opts.stage_window` does.
"""

import json

import numpy as np

from opts import binary as B
from opts import binproposal as P
from opts import quote
from opts.common import CURRENCIES, RESULTS
from opts.stage_bounds import read_csv, write_csv
from opts.stage_ladder import ladder_step, level_deviations
from opts.stage_window import push_costs

# The rung spacing, in standard deviations of the bet's life.
ALPHA = 0.5
# The ladder's half-length, in standard deviations of the bet's life.
HALF_WIDTH_SD = 2.5
# The lag, in basis points, that a price may carry. It is the markout spread of `config/production-genesis.toml`.
LAG_BPS = {"BTC": 1.68, "ETH": 2.53}
# The cut-offs tried, in minutes.
CUTOFF_GRID_MIN = (1, 2, 5, 10, 15, 20, 30, 45, 60)


def lag_spread_at_the_money(cur, cutoff_min, window_min, atm):
    """Returns the lag term of the spread, as a width, at the money `cutoff_min` minutes before the expiry.

    The argument `atm` is the quoted level in vol points.
    """
    tau = cutoff_min / 60.0 / 8760.0
    d = B.delta_per_bp(1.0, 1.0, atm, 0.0, 0.0, tau, min(window_min / 60.0 / 8760.0, tau), median=True)
    return float(B.lag_spread(d, LAG_BPS[cur]))


def q10_row(ladder_rows, cur, kind):
    """Returns the `ladder.csv` row at the 10th percentile level.

    The row is that of the currency and kind, at the proposal's spacing and length.
    """
    return [r for r in ladder_rows if r["currency"] == cur and r["kind"] == kind and r["vol_regime"] == "q10" and r["alpha"] == ALPHA
            and r["half_width_sd"] == HALF_WIDTH_SD][0]


def listing_steps(kind, sds, spot):
    """Returns the strike step in dollars at each listing level, as a list.

    The argument `sds` maps a kind to the deviations of the bet's life at the listing levels, as fractions of the index.
    The daily and weekly deviations are at the same positions, because one index value gives both. A weekly step is
    keyed to the daily step of the same level.
    """
    return [ladder_step(kind, ALPHA, sd, spot, ladder_step("daily", ALPHA, sds["daily"][i], spot) if kind == "weekly" else None)
            for i, sd in enumerate(sds[kind])]


def tightest_step(kind, sds, spot):
    """Returns the smallest strike step that the ladder lists at `spot`, at any listing level in `sds`.

    Rounding is to the nearest number in the logarithm. A weekly step can therefore fall as the daily step grows, and
    the smallest step is not always at the lowest level.
    """
    return min(listing_steps(kind, sds, spot))


def step_pairs(sds, spot):
    """Returns the distinct `(weekly step, daily step)` pairs in dollars that a week can be listed with at `spot`.

    The pairs come from the listing levels `sds`, and the list is sorted. The daily step is the one that the week's
    days are held at.
    """
    return sorted({(w, ladder_step("daily", ALPHA, sds["daily"][i], spot)) for i, w in enumerate(listing_steps("weekly", sds, spot))})


def q10_deviations(ladder_rows, cur, kind):
    """Returns the deviations of the bet's life at the 10th percentile level alone.

    For a weekly bet, the result also has the daily bet's deviation. It has the shape that `tightest_step` reads.
    """
    return {k: [q10_row(ladder_rows, cur, k)["sd_bps"] / 1e4] for k in ((kind, "daily") if kind == "weekly" else (kind,))}


def rung_spacing_bps(cur, kind, ladder_rows, spot, sds=None):
    """Returns the ladder's tightest rung spacing, in basis points of the index.

    The spacing is measured at the listing levels `sds`, or at the 10th percentile level alone when `sds` is `None`.
    It is the smallest strike step that the rule rounds to. The quote lists a ladder that is as tight as this in nine
    hours of ten. The window and the ceiling are set on it.
    """
    return tightest_step(kind, sds or q10_deviations(ladder_rows, cur, kind), spot) / spot * 1e4


def spot_band(cur, kind, ladder_rows, spot, window_min, sds=None):
    """Returns the lowest and highest prices of the index, in USD, between which the settlement window and its rule
    hold.

    The rule uses the smallest step over the listing levels `sds`, or the 10th percentile level alone when `sds` is
    `None`. That step is the round number nearest half a deviation at the price. A price is in the band when two
    conditions hold. The smallest step at that price is the same as at `spot`. And a bad quote moves the window's
    average by no more than `REACH` of the rung that the step leaves. The band is the unbroken run of such prices
    around the reference price `spot` on a 0.5% grid, and is searched up to 200 grid points each way.
    """
    sds = sds or q10_deviations(ladder_rows, cur, kind)
    step = tightest_step(kind, sds, spot)
    shift = P.bad_quote_shift_bps(window_min)
    ok = lambda s: tightest_step(kind, sds, s) == step and shift <= P.REACH * step / s * 1e4
    lo = hi = spot  # The unbroken run of prices on a 0.5% grid that holds the reference price. Past a gap, the rule fails somewhere between.
    for i in range(1, 201):
        if not ok(spot * 1.005 ** i):
            break
        hi = spot * 1.005 ** i
    for i in range(1, 201):
        if not ok(spot * 1.005 ** -i):
            break
        lo = spot * 1.005 ** -i
    return lo, hi


def ceiling_spacing_bps(spacing_bps, spot, band_high):
    """Returns the tightest rung, in basis points, that the band allows.

    The step is fixed in dollars, so the tightest rung is the one at the band's top, `band_high`. The payout ceilings
    are priced on a push of a quarter of this rung, so that they hold anywhere in the band.
    """
    return spacing_bps * spot / band_high


def run():
    """Derives the rules of each currency and kind, writes `binary_rules.json` and the five tables, and returns the
    rules.
    """
    short = json.loads((RESULTS / "short.json").read_text())
    ladder = json.loads((RESULTS / "ladder.json").read_text())
    ladder_rows = read_csv(RESULTS / "ladder.csv")
    flips = read_csv(RESULTS / "window_flip.csv")
    tails = read_csv(RESULTS / "jump_tails.csv")
    out, rows, trade, cut_rows, refuse_rows, reach_rows = {}, [], [], [], [], []
    for cur in CURRENCIES:
        f = {k: {int(r["window_min"]): r["flip_mean"] for r in flips if r["currency"] == cur and r["kind"] == k} for k in P.KINDS}
        out[cur] = {"option_series_flip": f["daily"][P.OPTION_WINDOW_MIN], "kinds": {}}
        sds = {k: level_deviations(cur, short[cur], k) for k in P.KINDS}
        for kind in P.KINDS:
            spacing_bps = rung_spacing_bps(cur, kind, ladder_rows, ladder[cur]["spot"], sds)
            w = P.pick_window(kind, spacing_bps)
            band = spot_band(cur, kind, ladder_rows, ladder[cur]["spot"], w, sds)
            ceiling_spacing = ceiling_spacing_bps(spacing_bps, ladder[cur]["spot"], band[1])

            def level(minutes, q):
                """Returns the quoted level at the quantile `q` of the last two years of the index, `minutes` before
                the expiry.
                """
                return float(np.quantile(quote.levels_at(cur, short[cur], kind, minutes / 60.0)[-24 * 730:], q))

            spreads = {c: lag_spread_at_the_money(cur, c, w, level(c, 0.5)) for c in CUTOFF_GRID_MIN}
            c = P.pick_cutoff(w, spreads)
            for lab, q in (("q10", 0.1), ("q50", 0.5), ("q90", 0.9)):
                for cm in CUTOFF_GRID_MIN:
                    cut_rows.append({"currency": cur, "kind": kind, "level": lab, "atm_pts": level(cm, q), "window_min": w, "cutoff_min": cm,
                                     "lag_spread_at_the_money": lag_spread_at_the_money(cur, cm, w, level(cm, q))})
                reach = [cm for cm in CUTOFF_GRID_MIN if cm >= w and lag_spread_at_the_money(cur, cm, w, level(cm, q)) <= P.MAX_SPREAD]
                refuse_rows.append({"currency": cur, "kind": kind, "level": lab, "atm_pts": level(c, q), "first_cutoff_min_within_max_spread": reach[0] if reach else None})
            lvl = {lab: level(c, q) for lab, q in (("q10", 0.1), ("q50", 0.5), ("q90", 0.9))}
            for wm in P.WINDOW_GRID_MIN:
                if wm <= P.LIFE_MIN[kind] // 2:
                    trade.append({"currency": cur, "kind": kind, "window_min": wm, "flip_mean": f[kind].get(wm), "bad_quote_shift_bps": P.bad_quote_shift_bps(wm),
                                  "bad_quote_shift_over_rung": P.bad_quote_shift_bps(wm) / spacing_bps,
                                  "variance_kept": float(B.t_eff(P.LIFE_MIN[kind], wm) / P.LIFE_MIN[kind])})
            costs = {rch: push_costs(cur, rch * ceiling_spacing, P.DIVERGENCE_BPS) for rch in P.REACHES}
            for rch, cost in costs.items():
                reach_rows.append({"currency": cur, "kind": kind, "reach_of_a_rung": rch, "shift_bps": rch * ceiling_spacing, "cheapest_push_usd": cost["cheapest"],
                                   "payout_ceiling_usdc": P.payout_ceiling(cost["cheapest"], w)})
            cost = costs[P.REACH]
            e = {"window_min": w, "cutoff_min": c, "alpha": ALPHA, "half_width_sd": HALF_WIDTH_SD, "vol_ratio": short[cur]["ratios"][kind],
                 "base_spread": max(P.base_spread([r for r in tails if r["currency"] == cur and r["horizon"] == h]) for h in P.LIFE_MIN if P.LIFE_MIN[h] <= P.LIFE_MIN[kind]),
                 "spacing_bps": spacing_bps, "spot_band_low_usd": band[0], "spot_band_high_usd": band[1], "ceiling_spacing_bps": ceiling_spacing, "shift_bps": P.REACH * ceiling_spacing, "attack_cost_usd": cost, "payout_ceiling_usdc": P.payout_ceiling(cost["cheapest"], w),
                 "payout_ceiling_one_sweep_usdc": P.payout_ceiling(cost["cheapest"]), "bad_quote_shift_bps": P.bad_quote_shift_bps(w), "flip_mean": f[kind].get(w),
                 "lag_spread_at_cutoff": spreads[c], "max_spread": P.MAX_SPREAD, "level_at_cutoff": lvl}
            if kind == "weekly":
                e["step_pairs_usd"] = [list(p) for p in step_pairs(sds, ladder[cur]["spot"])]
            out[cur]["kinds"][kind] = e
            rows.append({"currency": cur, "kind": kind} | {k: v for k, v in e.items() if not isinstance(v, (dict, list))} | {f"attack_{k}": v for k, v in cost.items()})
    for r in trade:
        r["payout_ceiling_usdc"] = P.payout_ceiling(out[r["currency"]]["kinds"][r["kind"]]["attack_cost_usd"]["cheapest"], r["window_min"])
    write_csv(RESULTS / "binary_rules.csv", rows)
    write_csv(RESULTS / "binary_window_tradeoff.csv", trade)
    write_csv(RESULTS / "binary_cutoff.csv", cut_rows)
    write_csv(RESULTS / "binary_refusal.csv", refuse_rows)
    write_csv(RESULTS / "binary_reach.csv", reach_rows)
    (RESULTS / "binary_rules.json").write_text(json.dumps(out, indent=1))
    return out

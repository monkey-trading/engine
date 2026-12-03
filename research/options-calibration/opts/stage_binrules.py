"""The `binrules` stage: window, cut-off, base spread and payout ceiling for each expiry."""

import json

import numpy as np

from opts import binary as B
from opts import binproposal as P
from opts import quote
from opts.common import CURRENCIES, RESULTS
from opts.stage_bounds import read_csv, write_csv
from opts.stage_ladder import ladder_step
from opts.stage_window import push_costs

ALPHA = 0.5  # rung spacing, standard deviations of the bet's life
HALF_WIDTH_SD = 2.5  # ladder half-length, standard deviations of the quoted level
LAG_BPS = {"BTC": 1.68, "ETH": 2.53}  # the markout spread of config/production-genesis.toml, the lag a price may carry
CUTOFF_GRID_MIN = (1, 2, 5, 10, 15, 20, 30, 45, 60)


def lag_spread_at_the_money(cur, cutoff_min, window_min, atm):
    """The lag term of the spread, a width, at the money `cutoff_min` before the expiry, for a quoted level `atm` (vol points)."""
    tau = cutoff_min / 60.0 / 8760.0
    d = B.delta_per_bp(1.0, 1.0, atm, 0.0, 0.0, tau, min(window_min / 60.0 / 8760.0, tau), median=True)
    return float(B.lag_spread(d, LAG_BPS[cur]))


def rung_spacing_bps(cur, kind, ladder_rows, spot):
    """The ladder's rung spacing at the 10th percentile level, in bps of the index: the strike step the rule rounds to there, which
    is as tight a ladder as the quote lists in nine hours of ten. The window and the ceiling are set on it."""
    row = [r for r in ladder_rows if r["currency"] == cur and r["kind"] == kind and r["vol_regime"] == "q10" and r["alpha"] == ALPHA
           and r["half_width_sd"] == HALF_WIDTH_SD][0]
    return row["step_usd"] / spot * 1e4


def spot_band(cur, kind, ladder_rows, spot, window_min):
    """The prices of the index between which the settlement window and its rule still hold on the ladder as it rounds: the step at
    the 10th percentile level is the one used (the round number nearest half a deviation at that price), and a bad quote
    moves the window's average by no more than `REACH` of the rung it leaves. Prices in USD, the unbroken run around the reference price on a 0.5% grid."""
    row = [r for r in ladder_rows if r["currency"] == cur and r["kind"] == kind and r["vol_regime"] == "q10" and r["alpha"] == ALPHA
           and r["half_width_sd"] == HALF_WIDTH_SD][0]
    step, sd = row["step_usd"], row["sd_bps"] / 1e4
    shift = P.bad_quote_shift_bps(window_min)
    daily_sd = None
    if kind == "weekly":
        daily_sd = [r for r in ladder_rows if r["currency"] == cur and r["kind"] == "daily" and r["vol_regime"] == "q10" and r["alpha"] == ALPHA
                    and r["half_width_sd"] == HALF_WIDTH_SD][0]["sd_bps"] / 1e4

    def step_at(s):
        return ladder_step(kind, ALPHA, sd, s, ladder_step("daily", ALPHA, daily_sd, s) if daily_sd else None)

    ok = lambda s: step_at(s) == step and shift <= P.REACH * step / s * 1e4
    lo = hi = spot  # the unbroken run of prices on a 0.5% grid that holds the reference price: past a gap the rule fails somewhere between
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
    """The tightest rung in bps the band allows, with the step fixed in dollars: the rung at the band's top. The payout ceilings are
    priced on a push of a quarter of it, so that they hold anywhere in the band."""
    return spacing_bps * spot / band_high


def run():
    short = json.loads((RESULTS / "short.json").read_text())
    ladder = json.loads((RESULTS / "ladder.json").read_text())
    ladder_rows = read_csv(RESULTS / "ladder.csv")
    flips = read_csv(RESULTS / "window_flip.csv")
    tails = read_csv(RESULTS / "jump_tails.csv")
    out, rows, trade, cut_rows, refuse_rows, reach_rows = {}, [], [], [], [], []
    for cur in CURRENCIES:
        f = {k: {int(r["window_min"]): r["flip_mean"] for r in flips if r["currency"] == cur and r["kind"] == k} for k in P.KINDS}
        out[cur] = {"option_series_flip": f["daily"][P.OPTION_WINDOW_MIN], "kinds": {}}
        for kind in P.KINDS:
            spacing_bps = rung_spacing_bps(cur, kind, ladder_rows, ladder[cur]["spot"])
            w = P.pick_window(kind, spacing_bps)
            band = spot_band(cur, kind, ladder_rows, ladder[cur]["spot"], w)
            ceiling_spacing = ceiling_spacing_bps(spacing_bps, ladder[cur]["spot"], band[1])

            def level(minutes, q):
                """The quoted level, at the quantile q of the index's history, `minutes` before the expiry."""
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
            out[cur]["kinds"][kind] = e
            rows.append({"currency": cur, "kind": kind} | {k: v for k, v in e.items() if not isinstance(v, dict)} | {f"attack_{k}": v for k, v in cost.items()})
    for r in trade:
        r["payout_ceiling_usdc"] = P.payout_ceiling(out[r["currency"]]["kinds"][r["kind"]]["attack_cost_usd"]["cheapest"], r["window_min"])
    write_csv(RESULTS / "binary_rules.csv", rows)
    write_csv(RESULTS / "binary_window_tradeoff.csv", trade)
    write_csv(RESULTS / "binary_cutoff.csv", cut_rows)
    write_csv(RESULTS / "binary_refusal.csv", refuse_rows)
    write_csv(RESULTS / "binary_reach.csv", reach_rows)
    (RESULTS / "binary_rules.json").write_text(json.dumps(out, indent=1))
    return out

"""The `binrules` stage: window, cut-off, base spread and payout ceiling for each expiry."""

import json

from opts import binary as B
from opts import binproposal as P
from opts.common import CURRENCIES, RESULTS
from opts.stage_bounds import read_csv, write_csv

ALPHA = 0.5  # rung spacing, standard deviations of the bet's life
HALF_WIDTH_SD = 2.5  # ladder half-length, standard deviations of the quoted level
LAG_BPS = {"BTC": 1.68, "ETH": 2.53}  # the markout spread of config/production-genesis.toml, the lag a price may carry
CUTOFF_GRID_MIN = (1, 2, 5, 10, 15, 20, 30, 45, 60)


def lag_spread_at_the_money(cur, cutoff_min, window_min, atm):
    """The lag term of the spread at the money `cutoff_min` before the expiry, for a quoted level `atm` (vol points)."""
    tau = cutoff_min / 60.0 / 8760.0
    d = B.delta_per_bp(1.0, 1.0, atm, 0.0, 0.0, tau, min(window_min / 60.0 / 8760.0, tau))
    return float(abs(d) * LAG_BPS[cur])


def run():
    from opts.stage_window import attack_cost

    short = json.loads((RESULTS / "short.json").read_text())
    ladder = json.loads((RESULTS / "ladder.json").read_text())
    flips = read_csv(RESULTS / "window_flip.csv")
    tails = read_csv(RESULTS / "jump_tails.csv")
    books = read_csv(RESULTS / "book_depth.csv")
    out, rows, trade, cut_rows = {}, [], [], []
    for cur in CURRENCIES:
        f = {k: {int(r["window_min"]): r["flip_mean"] for r in flips if r["currency"] == cur and r["kind"] == k} for k in P.KINDS}
        out[cur] = {"option_series_flip": f["daily"][P.OPTION_WINDOW_MIN], "kinds": {}}
        for kind in P.KINDS:
            ratio = short[cur]["ratios"][kind]
            spacing_bps = ALPHA * ladder[cur]["kinds"][kind]["sd_bps_median"]
            w = P.pick_window(kind, spacing_bps)
            q90 = ladder[cur]["dvol"]["q90"] * ratio
            spreads = {c: lag_spread_at_the_money(cur, c, w, q90) for c in CUTOFF_GRID_MIN}
            c = P.pick_cutoff(w, spreads)
            for lab, lvl in (("q50", ladder[cur]["dvol"]["q50"]), ("q90", ladder[cur]["dvol"]["q90"])):
                for cm in CUTOFF_GRID_MIN:
                    cut_rows.append({"currency": cur, "kind": kind, "vol": lab, "atm_pts": lvl * ratio, "window_min": w, "cutoff_min": cm,
                                     "lag_spread_at_the_money": lag_spread_at_the_money(cur, cm, w, lvl * ratio)})
            shift = P.REACH * spacing_bps
            cost = attack_cost(books, {cur: shift})[cur]
            e = {"window_min": w, "cutoff_min": c, "alpha": ALPHA, "half_width_sd": HALF_WIDTH_SD, "vol_ratio": ratio,
                 "base_spread": P.base_spread([r for r in tails if r["currency"] == cur and r["horizon"] == kind]),
                 "spacing_bps": spacing_bps, "shift_bps": shift, "attack_cost_usd": cost, "payout_ceiling_usdc": P.payout_ceiling(cost["cheapest"], w), "payout_ceiling_one_sweep_usdc": P.payout_ceiling(cost["cheapest"]),
                 "bad_quote_shift_bps": P.bad_quote_shift_bps(w), "flip_mean": f[kind].get(w), "lag_spread_at_cutoff": spreads[c]}
            for wm in P.WINDOW_GRID_MIN:
                if wm <= P.LIFE_MIN[kind] // 2:
                    trade.append({"currency": cur, "kind": kind, "window_min": wm, "flip_mean": f[kind].get(wm), "bad_quote_shift_bps": P.bad_quote_shift_bps(wm),
                                  "bad_quote_shift_over_rung": P.bad_quote_shift_bps(wm) / spacing_bps, "payout_ceiling_usdc": P.payout_ceiling(cost["cheapest"], wm),
                                  "variance_kept": float(B.t_eff(P.LIFE_MIN[kind], wm) / P.LIFE_MIN[kind])})
            out[cur]["kinds"][kind] = e
            rows.append({"currency": cur, "kind": kind} | {k: v for k, v in e.items() if not isinstance(v, dict)}
                        | {f"attack_{k}": v for k, v in cost.items()})
    write_csv(RESULTS / "binary_rules.csv", rows)
    write_csv(RESULTS / "binary_window_tradeoff.csv", trade)
    write_csv(RESULTS / "binary_cutoff.csv", cut_rows)
    (RESULTS / "binary_rules.json").write_text(json.dumps(out, indent=1))
    return out

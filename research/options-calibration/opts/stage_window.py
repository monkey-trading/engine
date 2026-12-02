"""The `window` stage: the settlement average for each expiry length."""

import json

import numpy as np

from opts import io
from opts import window as W
from opts.common import CURRENCIES, RESULTS
from opts.stage_bounds import write_csv

WINDOWS_MIN = (1, 2, 5, 10, 15, 30, 60)
LIFE_MIN = {"hourly": 60, "daily": 1440, "weekly": 10_080}
OFFSETS_SD = (-1.0, -0.5, 0.0, 0.5, 1.0)
SOURCES = 2  # the index is the mean of two venues' prices
SWEEP_BPS = (2, 5, 10, 20, 50, 100, 200)


def run_prices(cur):
    """Gap, flip and wick tables on the one-minute candles of a market."""
    ts, hi, lo, close = io.index_minutes(f"{cur}-USD")
    wick = W.wick_quantiles(hi, lo, close)
    gap_rows, flip_rows = [], []
    for kind, life in LIFE_MIN.items():
        idx0 = W.expiry_indices(ts, kind)
        for w in WINDOWS_MIN:
            if w > life // 2:
                continue
            need = max(w, life // 2)
            idx = W.complete_windows(ts, idx0, need)
            if len(idx) < 30:
                continue
            last, avg = W.last_and_average(close, idx, w)
            g = W.gap_quantiles(last, avg)
            half = life // 2
            sd = float(np.std(np.log(close[idx - 1] / close[idx - half])))
            fl = W.flip_share(close, idx, life, w, OFFSETS_SD, sd)
            gap_rows.append({"currency": cur, "kind": kind, "window_min": w, "expiries": int(len(idx))} | {f"gap_{k}": v for k, v in g.items()}
                             | {"bad_minute_shift_q99.99": W.bad_minute_shift(wick["q99.99"], SOURCES, w),
                                "bad_minute_shift_max": W.bad_minute_shift(wick["max"], SOURCES, w), "sd_half_life": sd})
            flip_rows.append({"currency": cur, "kind": kind, "window_min": w, "expiries": int(len(idx)),
                              "flip_mean": float(np.mean(list(fl.values())))} | {f"flip_at_{z:+g}sd": v for z, v in fl.items()})
    return gap_rows, flip_rows, {"minute_range": wick, "minutes": int(len(ts))}


def run_books(cur):
    """For each depth in bps: the notional and sweep cost on the thinner side of each venue's book, over the snapshots."""
    rows = []
    for venue in ("coinbase", "kraken"):
        files = W.snapshots(venue, f"{cur}-USD")
        per = {d: [] for d in SWEEP_BPS}
        for f in files:
            bids, asks = W.read_book(f)
            mid = 0.5 * (bids[0][0] + asks[0][0])
            for d in SWEEP_BPS:
                nb, cb = W.sweep(bids, mid, d)
                na, ca = W.sweep(asks, mid, d)
                per[d].append((min(nb, na), min(cb, ca)))
        for d, v in per.items():
            if v:
                n = np.array(v)
                rows.append({"currency": cur, "venue": venue, "depth_bps": d, "snapshots": len(v),
                             "notional_median": float(np.median(n[:, 0])), "notional_min": float(n[:, 0].min()),
                             "sweep_cost_median": float(np.median(n[:, 1])), "sweep_cost_min": float(n[:, 1].min())})
    return rows


def push_costs(cur, shift_bps, divergence_bps):
    """Cheapest way to move the index mean by `shift_bps` once, USD: one venue by twice the shift, which the engine's divergence
    limit allows only up to `divergence_bps` between the venues, or both by the shift, each swept to its own depth in the thinnest
    snapshot of its thinner side. Returns None when a venue has no snapshot, and no one-venue figure when the push is past that limit."""
    per = {}
    for venue in ("coinbase", "kraken"):
        files = W.snapshots(venue, f"{cur}-USD")
        if not files:
            return None
        per[venue] = {}
        for d in (shift_bps, 2.0 * shift_bps):
            costs = []
            for f in files:
                bids, asks = W.read_book(f)
                mid = 0.5 * (bids[0][0] + asks[0][0])
                costs.append(min(W.sweep(bids, mid, d)[1], W.sweep(asks, mid, d)[1]))
            per[venue][d] = min(costs)
    both = sum(c[shift_bps] for c in per.values())
    if 2.0 * shift_bps > divergence_bps:  # one venue so far from the other and the engine gives no price
        return {"one_venue": None, "both_venues": both, "cheapest": both}
    one = min(c[2.0 * shift_bps] for c in per.values())
    return {"one_venue": one, "both_venues": both, "cheapest": min(one, both)}


def run():
    gaps, flips, wick, books = [], [], {}, []
    for cur in CURRENCIES:
        g, f, w = run_prices(cur)
        gaps += g
        flips += f
        wick[cur] = w
        books += run_books(cur)
    write_csv(RESULTS / "window_gap.csv", gaps)
    write_csv(RESULTS / "window_flip.csv", flips)
    if books:
        write_csv(RESULTS / "book_depth.csv", books)
    (RESULTS / "window.json").write_text(json.dumps(wick, indent=1))
    return gaps, flips, books

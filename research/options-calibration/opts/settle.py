"""The settlement average against a single print, on one-minute candles."""

import numpy as np


def settlement_times(ts_s, hour=8):
    """Indices of the minute that ends at 08:00 UTC each day (the open of the minute starting at 08:00)."""
    mins = (ts_s // 60) % 1440
    return np.nonzero(mins == hour * 60)[0]


def average_and_print(close, ts_s, idx, window=30):
    """For each settlement minute index i: the single print (close of the minute before i) and the mean of the
    `window` minute closes ending there. Skips settlements with gaps in the window."""
    out_print, out_avg, keep = [], [], []
    for i in idx:
        lo = i - window
        if lo < 0:
            continue
        seg_t = ts_s[lo:i]
        if len(seg_t) != window or not np.all(np.diff(seg_t) == 60):
            continue
        out_print.append(close[i - 1])
        out_avg.append(close[lo:i].mean())
        keep.append(i)
    return np.array(out_print), np.array(out_avg), np.array(keep)


def payoff_gap(single, avg, strikes_rel, spot):
    """|payoff(single) - payoff(avg)| over a strike grid relative to the spot a day earlier, per unit of spot,
    for calls and puts, and the share of cases where the option's in-the-money status differs."""
    res = {}
    for k in strikes_rel:
        strike = spot * (1 + k)
        for kind, sign in (("call", 1), ("put", -1)):
            p1 = np.maximum(sign * (single - strike), 0.0)
            p2 = np.maximum(sign * (avg - strike), 0.0)
            res[(kind, k)] = {"mean_abs": float(np.mean(np.abs(p1 - p2) / spot)),
                              "q99_abs": float(np.quantile(np.abs(p1 - p2) / spot, 0.99)),
                              "flip": float(np.mean((p1 > 0) != (p2 > 0)))}
    return res


def bad_quote_shift(error, sources, duration_s, window_s=1800):
    """How far one source's bad quote of a relative size `error`, held `duration_s`, moves the index
    (the mean of `sources` quotes) at a single print and the time-weighted average over `window_s`."""
    single = error / sources
    return single, single * min(duration_s, window_s) / window_s

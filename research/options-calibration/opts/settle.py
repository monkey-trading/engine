"""This module compares the settlement average with a single print, on one-minute candles.

A settlement prints the last minute's close, or averages the closes of a window of minutes that ends at the
settlement time. The functions here measure how far those two differ, and how far a bad quote moves each.

This module does not read candles. `opts.stage_settle` reads them and calls these functions.
"""

import numpy as np


def settlement_times(ts_s, hour=8):
    """Returns the indices of the candles that open at `hour` o'clock UTC each day, which is 08:00 by default.

    The candle before each one is the last minute before the settlement time.
    """
    mins = (ts_s // 60) % 1440
    return np.nonzero(mins == hour * 60)[0]


def average_and_print(close, ts_s, idx, window=30):
    """Returns the single print, the average and the position of each settlement minute in `idx` that it keeps.

    For a settlement minute index `i`, the single print is the close of the minute before `i`. The average is the mean
    of the closes of the `window` minutes that end there. The function skips a settlement when the window has a gap or
    reaches before the start of the data. It returns three arrays, each with one entry for each settlement that it
    keeps.
    """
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
    """Returns the payoff differences between a single print and an average, for calls and puts over a strike grid.

    Each strike is `spot * (1 + k)` for a relative strike `k` in `strikes_rel`, where `spot` is the spot a day
    earlier. The result maps `(kind, k)` to three figures. The figure `mean_abs` is the mean absolute difference of
    the two payoffs per unit of spot. The figure `q99_abs` is its 99th percentile. The figure `flip` is the share of
    cases where one payoff is positive and the other is not.
    """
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
    """Returns how far one source's bad quote moves the index, at a single print and as an average over the window.

    The quote is wrong by the relative size `error` and is held for `duration_s` seconds. The index is the mean of the
    quotes of the `sources` sources. The average is time-weighted over `window_s` seconds. The function returns
    `(shift at a single print, shift of the average)`.
    """
    single = error / sources
    return single, single * min(duration_s, window_s) / window_s

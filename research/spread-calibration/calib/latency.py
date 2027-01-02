"""Measures latency arbitrage at a given spread and holding-time fee, and what each hold length is worth.

A trader who sees the venues `lag` seconds before the engine prices knows the engine's next `lag`
seconds. The rogue-operator study found that at a zero spread such a trader collects the index's whole
variation. With a spread, the trader trades only moves that are larger than the round trip. With a
profit fee that falls with the holding time, the trader must also choose how long to hold.

This module measures a simple strategy on each sampled hour. When the venues have moved at least `theta`
from the engine's index, the strategy opens a position at that index plus the spread, in the direction
of the venues' move. It holds the position for `hold` seconds. It then closes at the best index that the
last `lag` seconds before the close offer, less the spread. Positions do not overlap.

The strategy knows the move up to the moment that it opens, and the window in which it closes. What
happens in between is noise to it. The recorded path also carries the sample's own drift after large
moves, which is not the trader's edge. Each trade therefore counts twice, once with the later move as
recorded and once with the move mirrored, so that the outcome is that of a martingale.

For each (lag, hold, theta), the hour gives the sums of the positive and negative results per unit of
size. Any fee schedule can then be applied afterwards, because a schedule's take is
`(1 - fee(hold)) * positive - negative`.

This module does not choose a fee schedule. `calib/fee.py` calibrates the schedule from these sums.
"""

import numpy as np

DECIDE_S = 0.25
LAGS_S = (0.25, 1.0, 3.0)
HOLDS_S = (1, 3, 5, 10, 20, 30, 60, 120, 300, 600, 900, 1800)
THETAS_BPS = (1, 2, 3, 5, 8, 12, 20, 40)


def trades(t: np.ndarray, eligible: np.ndarray, hold: int) -> np.ndarray:
    """Returns the indices into `t` of the trades that the strategy takes.

    The strategy takes each eligible moment, provided that the previous position has closed. `t` and
    `hold` are in steps of the path, and a position opened at `t[i]` closes `hold` steps later.
    """
    idx = np.flatnonzero(eligible)
    taken, free_at = [], -1
    k = 0
    while k < len(idx):
        i = idx[k]
        if t[i] >= free_at:
            taken.append(i)
            free_at = t[i] + hold
            k = int(np.searchsorted(t[idx], free_at, side="left"))
        else:
            k += 1
    return np.asarray(taken, dtype=np.int64)


def hour_rows(h, spread: float, window_max, window_min, min_spread=None) -> list[dict]:
    """Returns one row for each (lag, hold, theta) on the sampled hour `h`.

    A row holds the sums of positive and negative results per unit of size, counted with each trade's
    later move as recorded and mirrored, and the trade count. `covered` is the share of decision times whose
    position closes inside the hour. `spread` is the size tier's spread, as a fraction of the mid price.
    `window_max(x, width)[i]` is the highest index in `x[i : i + width + 1]`, and `window_min` gives the lowest.

    When `min_spread` is given, each fill also pays the stress level's minimum spread at its moment, which
    is how the engine adds it. `min_spread` is the stress model's function, and it reads a path at 1 s steps.
    """
    rows = []
    span = h.analysis
    t = np.arange(span.start, span.stop, h.steps(DECIDE_S))
    every = h.steps(1.0)
    stress = np.zeros(len(h.x)) if min_spread is None else np.repeat(min_spread(h.x[::every], 1.0), every)[: len(h.x)]
    for lag_s in LAGS_S:
        lag = h.steps(lag_s)
        known = h.x[t] - h.x[t - lag]
        d = np.where(known >= 0, 1.0, -1.0)
        entry = h.x[t - lag]
        # The engine reads the stress level from the index it shows when it sequences the fill, which is
        # the index at `t - lag`.
        open_cost = spread + stress[t - lag]
        hi_w, lo_w = window_max(h.x, lag), window_min(h.x, lag)
        for hold_s in HOLDS_S:
            hold = h.steps(hold_s)
            fits = t + hold < len(h.x)
            end = np.minimum(t + hold - lag, len(hi_w) - 1)
            close = np.where(d > 0, hi_w[end], lo_w[end])
            close_cost = spread + stress[end]
            # The trader knows two parts of the result. The first is the venues' move when it opens, less
            # both fills' costs. The second is the best index of the last window when it closes. The move
            # between the two is unseen to the trader, and the rows count it as recorded and mirrored.
            seen_from = np.maximum(end, t)
            known_part = d * known - open_cost - close_cost + d * (close - h.x[seen_from])
            unseen = d * (h.x[seen_from] - h.x[t])
            for theta in THETAS_BPS:
                taken = trades(t, (d * known >= theta * 1e-4) & fits, hold)
                a = known_part[taken] + unseen[taken]
                b = known_part[taken] - unseen[taken]
                both = np.concatenate([a, b])
                rows.append({"market": h.market, "hour": h.hour, "stratum": h.stratum, "lag_s": lag_s, "hold_s": hold_s,
                             "theta_bps": theta, "positive": float(np.clip(both, 0, None).sum() / 2),
                             "negative": float(np.clip(-both, 0, None).sum() / 2), "trades": len(taken),
                             "covered": float(fits.mean())})
    return rows

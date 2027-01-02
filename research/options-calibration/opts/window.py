"""This module measures the settlement average of a binary bet, which is how far it lags the index, how it changes a
bet's answer, and what it costs to move.

It works on the index's one-minute candles and on snapshots of the venues' order books. The functions find the expiry
minutes, compare the last print with the average of the last minutes, and price the sweep of a book.

This module does not read the candles. `opts.io` does. It reads the order book snapshots itself. It does not run a
study or write a result. `opts.stage_window` does that.
"""

import csv
import gzip
from datetime import datetime, timezone
from functools import lru_cache

import numpy as np

from opts.common import RAW

# The length of each kind of bet's life, in seconds.
KINDS = {"hourly": 3600, "daily": 86_400, "weekly": 7 * 86_400}


def expiry_indices(ts_s, kind):
    """Returns the indices of the minutes that open at each expiry.

    The expiry is every hour for `"hourly"`, 08:00 UTC each day for `"daily"`, and 08:00 UTC each Friday for `"weekly"`.
    """
    ts = np.asarray(ts_s)
    if kind == "hourly":
        return np.nonzero(ts % 3600 == 0)[0]
    on = (ts // 60) % 1440 == 8 * 60
    if kind == "weekly":
        on &= ((ts // 86_400 + 3) % 7) == 4  # 1970-01-01 was a Thursday, so a Friday is 4 when Monday is 0.
    return np.nonzero(on)[0]


def complete_windows(ts_s, idx, need):
    """Returns the expiry indices in `idx` that have `need` consecutive minutes before them."""
    ts = np.asarray(ts_s)
    keep = [i for i in idx if i >= need and ts[i] - ts[i - need] == 60 * need]
    return np.array(keep, int)


def last_and_average(close, idx, w):
    """Returns, for each expiry minute `i` in `idx`, the close of the minute before it, and the mean of the `w` closes
    that end there.

    For `w` of one, the mean is the close itself, exactly.
    """
    c = np.asarray(close, float)
    idx = np.asarray(idx, int)
    return c[idx - 1], c[idx[:, None] + np.arange(-w, 0)[None, :]].mean(axis=1)


def gap_quantiles(last, avg):
    """Returns the quantiles 0.5, 0.9, 0.99 and 0.999, and the maximum, of the relative gap between the average and
    the last print.
    """
    g = np.abs(avg - last) / last
    return {f"q{q * 100:g}": float(np.quantile(g, q)) for q in (0.5, 0.9, 0.99, 0.999)} | {"max": float(g.max())}


def half_life_reference(close, idx, life_min):
    """Returns the index half a life before each expiry, which is the close of the minute that ends then.

    A candle is keyed by its opening time. The last print before an expiry is therefore `close[idx - 1]`, and the one
    `half` minutes earlier is `close[idx - 1 - half]`.
    """
    return np.asarray(close, float)[np.asarray(idx) - 1 - life_min // 2]


def flip_share(close, idx, life_min, w, offsets_sd, sd):
    """Returns, for each offset in `offsets_sd`, the share of bets whose answer changes between the last print and the
    average.

    The strikes are at the offsets from the index half a life before the expiry. An offset is in standard deviations,
    with `sd` a fraction of the index.
    """
    c = np.asarray(close, float)
    last, avg = last_and_average(c, idx, w)
    ref = half_life_reference(c, idx, life_min)
    out = {}
    for z in offsets_sd:
        k = ref * np.exp(z * sd)
        out[z] = float(np.mean((last >= k) != (avg >= k)))
    return out


def wick_quantiles(hi, lo, close, qs=(0.99, 0.999, 0.9999)):
    """Returns the quantiles `qs` of the range of each minute as a share of its close, and the maximum."""
    r = (np.asarray(hi, float) - np.asarray(lo, float)) / np.asarray(close, float)
    return {f"q{q * 100:g}": float(np.quantile(r, q)) for q in qs} | {"max": float(r.max())}


def bad_minute_shift(wick, sources, w):
    """Returns how far one source's bad minute of range `wick` moves the average of `w` minutes of the index.

    The index is the mean of `sources` quotes. The shift is the wick over the sources, held for one minute of the `w`.
    """
    return wick / sources / w


@lru_cache(maxsize=64)
def read_book(path):
    """Returns `(bids, asks)` from an order book snapshot file, each a list of `(price, size)` with the best price
    first.
    """
    with gzip.open(path, "rt", newline="") as fh:
        r = csv.reader(fh)
        next(r)
        rows = [(x[0], float(x[1]), float(x[2])) for x in r]
    bids = sorted((p, s) for sd, p, s in rows if sd == "b")[::-1]
    asks = sorted((p, s) for sd, p, s in rows if sd == "a")
    return bids, asks


def sweep(side, mid, depth_bps):
    """Returns `(notional in USD, cost in USD)` of pushing one side of a book `depth_bps` basis points away from `mid`.

    The argument `side` is the asks, to push the price up, or the bids, with the best price first. The cost is the
    sweep's slippage against the mid, and again on the way out. It is the round trip that an attacker pays if the book
    gave the liquidity back at once.
    """
    notional = cost = 0.0
    for p, s in side:
        if abs(p / mid - 1.0) * 1e4 > depth_bps:
            break
        notional += p * s
        cost += abs(p - mid) * s
    return notional, 2.0 * cost


def snapshots(venue, symbol):
    """Returns the order book snapshot files of the venue and symbol, sorted by name, or an empty list when there are
    none.
    """
    d = RAW / "depth" / venue / symbol
    return sorted(d.glob("*.csv.gz")) if d.exists() else []


def parse_stamp(name):
    """Returns the UTC time in the first 15 characters of a snapshot file's name, in the form `YYYYmmddTHHMMSS`."""
    return datetime.strptime(name[:15], "%Y%m%dT%H%M%S").replace(tzinfo=timezone.utc)

"""This module builds price paths at the trigger's resolution, in bins of 10 seconds, from the cap study's hourly bars.

A loss-rate trigger reads the house's realised loss over windows of one to sixty minutes. The honest flow is therefore
settled on a path of 10-second bins.

Each open hour of a market's bars becomes 360 bins. The bars are those of `research/cap-calibration`, which record log
moves against the hour's open, with the gap from the last close. The 360 bins form a Brownian bridge from the hour's
open to its close. The bridge's variance is the hour's Parkinson variance. The hour's own volatility, its gaps and its
sessions therefore carry over. A closed hour holds the last price.

The cap study takes each market's mean open-hour return off the market's gaps, and this module does the same. The
trend of the history then does not decide who wins.

This module does not settle any positions. `trigger/honest.py` does that."""

from dataclasses import dataclass

import numpy as np

BIN_S = 10.0
BINS_PER_HOUR = 360
CLOSED = np.iinfo(np.int32).min


@dataclass
class Path:
    """One market's log price in each bin, relative to its first open, and whether the market trades in the bin."""

    x: np.ndarray  # The log price at each bin's start, with shape (hours * 360,).
    is_open: np.ndarray  # Whether the market trades in each bin, as booleans with shape (hours * 360,).
    hour_min: np.ndarray  # The lowest value of `x` within each hour, with shape (hours,).
    hour_max: np.ndarray  # The highest value of `x` within each hour, with shape (hours,).

    @property
    def bins(self) -> int:
        return len(self.x)


def bridge(n: int, sd: np.ndarray, rng: np.random.Generator) -> np.ndarray:
    """Returns an array of shape (hours, n) that holds one Brownian bridge for each hour. Each bridge runs from 0 to 0 over `n` steps, and its total variance is `sd**2`."""
    steps = rng.standard_normal((len(sd), n)) * (np.asarray(sd)[:, None] / np.sqrt(n))
    walk = np.concatenate([np.zeros((len(sd), 1)), np.cumsum(steps, axis=1)], axis=1)
    frac = np.arange(n + 1) / n
    return (walk - frac * walk[:, -1:])[:, :n]


def from_bars(moves: np.ndarray, rng: np.random.Generator, demean: bool = True) -> Path:
    """Returns a market's path of 10-second bins, built from its hourly bars `moves`.

    `moves` is an int32 array of shape (hours, 4). Each row holds the gap, the high, the low and the close, in millionths
    of the log price against the hour's open. A closed hour is marked with `CLOSED`. When `demean` is true, the mean
    open-hour return is taken off the gaps."""
    is_open_h = moves[:, 0] != CLOSED
    m = np.where(is_open_h[:, None], moves, 0).astype(np.float64) / 1e6
    gap, hi, lo, cl = m[:, 0], m[:, 1], m[:, 2], m[:, 3]
    if demean and is_open_h.any():
        gap = gap - np.where(is_open_h, (gap + cl)[is_open_h].mean(), 0.0)
    log_close = np.cumsum(gap + cl)
    log_open = log_close - cl
    sd = np.where(is_open_h, (hi - lo) / np.sqrt(4 * np.log(2)), 0.0)
    frac = np.arange(BINS_PER_HOUR) / BINS_PER_HOUR
    x = log_open[:, None] + cl[:, None] * frac + bridge(BINS_PER_HOUR, sd, rng)
    # A closed hour holds the last close. The first hours, before any open hour, hold the first open.
    held = np.where(is_open_h, 0, 1)
    last_close = np.concatenate([[log_open[np.argmax(is_open_h)] if is_open_h.any() else 0.0], log_close[:-1]])
    x = np.where(held[:, None] == 1, last_close[:, None], x)
    is_open = np.repeat(is_open_h, BINS_PER_HOUR)
    return Path(x=x.ravel(), is_open=is_open, hour_min=x.min(axis=1), hour_max=x.max(axis=1))


def from_array(x: np.ndarray, is_open: np.ndarray | None = None) -> Path:
    """Returns a path built from a log price for each bin. The path is padded to whole hours with the last value."""
    n = -(-len(x) // BINS_PER_HOUR) * BINS_PER_HOUR
    padded = np.concatenate([x, np.full(n - len(x), x[-1])])
    open_ = np.ones(n, dtype=bool) if is_open is None else np.concatenate([is_open, np.zeros(n - len(x), dtype=bool)])
    h = padded.reshape(-1, BINS_PER_HOUR)
    return Path(x=padded, is_open=open_, hour_min=h.min(axis=1), hour_max=h.max(axis=1))


def next_open(is_open: np.ndarray) -> np.ndarray:
    """Returns, for each bin, the index of the first open bin at or after it. The index is `len(is_open)` when no open bin follows."""
    n = len(is_open)
    idx = np.where(is_open, np.arange(n), n)
    return np.minimum.accumulate(idx[::-1])[::-1]


class Crossings:
    """Finds the first crossings of a level on a `Path`, which close-outs need.

    A sparse table of hourly minima and maxima finds the first hour that reaches the level. The bins of that hour then
    give the first bin."""

    def __init__(self, path: Path):
        self.path = path
        self.lo = [path.hour_min]
        self.hi = [path.hour_max]
        k = 1
        while len(self.lo[-1]) > k:
            lo, hi = self.lo[-1], self.hi[-1]
            self.lo.append(np.minimum(lo[:-k], lo[k:]))
            self.hi.append(np.maximum(hi[:-k], hi[k:]))
            k *= 2

    def _scan(self, start: np.ndarray, stop: np.ndarray, level: np.ndarray, below: np.ndarray) -> np.ndarray:
        """Returns the first bin in [start, stop] at or past `level`, or -1 when there is none. Each range lies within one hour."""
        x = self.path.x
        width = BINS_PER_HOUR
        idx = start[:, None] + np.arange(width)[None, :]
        inside = idx <= stop[:, None]
        v = x[np.minimum(idx, len(x) - 1)]
        hit = inside & np.where(below[:, None], v <= level[:, None], v >= level[:, None])
        first = hit.argmax(axis=1)
        return np.where(hit.any(axis=1), start + first, -1)

    def _first_hour(self, h1: np.ndarray, h2: np.ndarray, level: np.ndarray, below: np.ndarray) -> np.ndarray:
        """Returns the first hour in [h1, h2] whose range reaches `level`, or -1 when there is none. The search descends the sparse table."""
        pos = h1.copy()
        for k in range(len(self.lo) - 1, -1, -1):
            span = 1 << k
            ok = pos + span - 1 <= h2
            at = np.minimum(pos, len(self.lo[k]) - 1)
            clear = np.where(below, self.lo[k][at] > level, self.hi[k][at] < level)
            pos = np.where(ok & clear, pos + span, pos)
        at = np.minimum(pos, len(self.lo[0]) - 1)
        reach = np.where(below, self.lo[0][at] <= level, self.hi[0][at] >= level)
        return np.where((pos <= h2) & reach, pos, -1)

    def first(self, start: np.ndarray, stop: np.ndarray, level: np.ndarray, below: np.ndarray, batch: int = 20_000) -> np.ndarray:
        """Returns, for each position, the first bin in (start, stop] where the path crosses `level`, or -1 when it never does.

        Where `below` is true, the path crosses the level when it is at or below it. Otherwise, it crosses the level when
        it is at or above it. The positions are processed in batches of `batch`."""
        out = np.full(len(start), -1, dtype=np.int64)
        for a in range(0, len(start), batch):
            s, e, lv, b = start[a : a + batch] + 1, stop[a : a + batch], level[a : a + batch], below[a : a + batch]
            res = np.full(len(s), -1, dtype=np.int64)
            live = s <= e
            hs, he = s // BINS_PER_HOUR, e // BINS_PER_HOUR
            # The part in the first hour.
            first_stop = np.minimum(e, (hs + 1) * BINS_PER_HOUR - 1)
            sel = np.flatnonzero(live)
            res[sel] = self._scan(s[sel], first_stop[sel], lv[sel], b[sel])
            # The whole hours between the first hour and the last.
            sel = np.flatnonzero(live & (res < 0) & (he - hs >= 2))
            if len(sel):
                hc = self._first_hour(hs[sel] + 1, he[sel] - 1, lv[sel], b[sel])
                got = hc >= 0
                if got.any():
                    g = sel[got]
                    res[g] = self._scan(hc[got] * BINS_PER_HOUR, hc[got] * BINS_PER_HOUR + BINS_PER_HOUR - 1, lv[g], b[g])
            # The part in the last hour.
            sel = np.flatnonzero(live & (res < 0) & (he > hs))
            if len(sel):
                res[sel] = self._scan(he[sel] * BINS_PER_HOUR, e[sel], lv[sel], b[sel])
            out[a : a + batch] = res
        return out

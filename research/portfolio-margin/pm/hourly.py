"""This module reads the cap study's hourly bars for the launch markets and turns them into returns.

The file `hourly_bars.npz` in `research/cap-calibration` holds the bars. For every UTC hour of 102 weeks and
every market, it has four log returns in millionths. The first is the hour's gap, which is its open against the
previous bar's close. The other three are its high, its low and its close, each against its own open. A closed
hour is `CLOSED`. The cap study's cleaning sets a gap across a one-hour step to zero.

`Hourly` keeps the bars of the launch markets, in the genesis order. It provides the following.

- `hour_ret[t, m]` is the return of market `m` in hour `t`. It is the hour's close plus its gap when the
  previous hour was open as well, and NaN when the hour is closed. The cleaning leaves that gap at zero, so the
  gap adds nothing. An hour that follows a closure carries only its move inside the bar, so a daily break's gap
  is not added. The closure's gap is read apart.
- `closure_gaps(m)` lists each closure of a market as its kind, its last open hour, its reopening hour and its
  gap. The gap is the log return from the last close to the reopening's open. The kinds are in
  `caps.gaps.KINDS`. A daily break lasts under 3 hours and a closure lasts 3 hours to under 40 hours. A weekend
  lasts 40 hours or more.
- `joint_hours(symbols)` gives the hours in which every one of several markets has a return.

This module does not compute statistics of the returns, which `comove` and `calibrate` do.
"""

import sys

import numpy as np

from pm.common import CAP, LAUNCH, UNIT, launch_symbols

for p in (CAP, LAUNCH):
    if str(p) not in sys.path:
        sys.path.append(str(p))

CLOSED = np.iinfo(np.int32).min


class Hourly:
    """The hourly bars and returns of the launch markets."""

    def __init__(self):
        from model.prices import load_bars

        bars, symbols = load_bars(CAP / "data" / "derived" / "hourly_bars.npz")
        keep = [symbols.index(s) for s in launch_symbols()]
        self.bars = bars[:, keep]
        self.symbols = [symbols[i] for i in keep]
        self.index = {s: i for i, s in enumerate(self.symbols)}
        self.is_open = self.bars[..., 0] != CLOSED
        gap = np.where(self.is_open, self.bars[..., 0], 0).astype(float) / UNIT
        close = np.where(self.is_open, self.bars[..., 3], 0).astype(float) / UNIT
        prev_open = np.vstack([np.zeros((1, len(self.symbols)), bool), self.is_open[:-1]])
        r = close + np.where(prev_open, gap, 0.0)
        self.hour_ret = np.where(self.is_open, r, np.nan)
        self.hours = self.bars.shape[0]

    def closure_gaps(self, symbol: str) -> list[tuple[str, int, int, float]]:
        """Returns each closure of `symbol` as its kind, last open hour, reopening hour and gap."""
        from caps.gaps import KINDS, closures, log_levels

        m = self.index[symbol]
        log_open, log_close = log_levels(self.bars, m)
        out = []
        for last, reopen in closures(self.is_open[:, m]):
            length = reopen - last - 1
            kind = next(k for k, lo, hi in KINDS if lo <= length < hi)
            out.append((kind, last, reopen, float(log_open[reopen] - log_close[last])))
        return out

    def joint_hours(self, symbols: list[str]) -> tuple[np.ndarray, np.ndarray]:
        """Returns the hour indices and the returns of the hours in which every one of `symbols` has a return."""
        cols = [self.index[s] for s in symbols]
        r = self.hour_ret[:, cols]
        ok = np.isfinite(r).all(axis=1)
        return np.flatnonzero(ok), r[ok]

"""This module measures how much the hourly reading of a price move changes the outcome of a position.

The account simulator reads one mark an hour. A move inside the hour therefore reaches the simulator as a
single jump from the hour's open to its close. The simulator can close a position only after that jump.
The rogue-operator study's 50 ms price grids give the same hours at any reading interval. The grids hold
Coinbase's last trades, weighted by volatility stratum, with the stress hours left out. This module reads them
every 60 s and at other intervals, and compares each result with one reading at the hour's end.

Consider a position opened at the start of a sampled hour with equity `e`, as a share of its notional. The
position closes at the first reading where its loss reaches `(1 - level) e`. If no reading does, it closes at
the hour's end. It ends past its balance when the loss at that closing reading is `e` or more. For each
market, margin `e` and reading interval, the module reports two figures, each averaged over a long and a
short position:

- the share of hours in which the position ends past its balance;
- the mean excess of the loss over `e`, per notional.

`z` is `e` divided by the root mean square of the market's hourly move in the same hours. A market with no
grid cannot be measured this way. `z_of_bands` therefore gives `z` for the first margin band's rate of every
launch market, so that such a market can be read at the ratio its own margin has.

This module does not run the account simulator, which `sim` does. The `cadence` stage of `run.py` writes its
tables.
"""

import numpy as np

from pm import horizon
from pm.context import LEVEL


def outcome(x: np.ndarray, e: float, step: int, level: float) -> tuple[float, float]:
    """Returns the past-balance share and the excess, averaged over a long and a short position.

    `x` is the log price of one hour, read every `step` samples and at the last sample. The excess is the loss
    over `e`, per notional.
    """
    idx = np.arange(step, len(x), step)
    if len(idx) == 0 or idx[-1] != len(x) - 1:
        idx = np.append(idx, len(x) - 1)
    d = np.expm1(x[idx] - x[0])
    share = excess = 0.0
    for loss in (-d, d):  # A long position loses when the price falls, and a short position when it rises.
        hit = np.flatnonzero(loss >= (1 - level) * e)
        final = loss[hit[0]] if len(hit) else loss[-1]
        share += float(final >= e) / 2
        excess += max(float(final) - e, 0.0) / 2
    return share, excess


def table(es=(0.0025, 0.005, 0.01, 0.02, 0.05), steps=(1, 10, 60, 300), level: float = LEVEL) -> list[dict]:
    """Returns one row for each market, margin `e` and reading interval.

    The intervals are the hour and each of `steps`, in seconds, from the longest to the shortest. Each row also
    gives the share and the excess as multiples of the hourly reading, or NaN where the hourly reading is zero.
    """
    rows, hs = horizon.load()
    out = []
    for market in sorted({r[0] for r in rows}):
        sel = [r for r in rows if r[0] == market]
        sd = float(np.sqrt(np.average([(x[-1] - x[0]) ** 2 for _, x, _ in sel], weights=[w for _, _, w in sel])))
        for e in es:
            base = None
            for step_s in (3600, *steps[::-1]):
                step = int(round(step_s / hs))
                rate = ex = tot = 0.0
                for _, x, w in sel:
                    r, m = outcome(x, e, min(step, len(x) - 1), level)
                    rate, ex, tot = rate + w * r, ex + w * m, tot + w
                row = {"market": market, "margin": e, "z": e / sd, "check_seconds": step_s, "past_balance_share": rate / tot, "mean_excess": ex / tot}
                if step_s == 3600:
                    base = row
                row["share_over_hourly"] = row["past_balance_share"] / base["past_balance_share"] if base["past_balance_share"] else float("nan")
                row["excess_over_hourly"] = row["mean_excess"] / base["mean_excess"] if base["mean_excess"] else float("nan")
                out.append(row)
    return out


def z_of_bands(ctx) -> list[dict]:
    """Returns `z` for each launch market's first margin band.

    A row has the first band's rate and the standard deviation of the market's hourly returns in the cap study's
    bars. It also has `z`, which is the rate divided by that standard deviation.
    """
    rows = []
    for s, spec in ctx.specs.items():
        r = ctx.hr.hour_ret[:, ctx.hr.index[s]]
        r = r[np.isfinite(r)]
        rows.append({"market": s, "class": spec.asset_class, "first_band": spec.bands[0][1], "hour_sd": float(r.std()), "z": spec.bands[0][1] / float(r.std())})
    return rows

"""The free option on a held sync: deciding, after the market has moved, whether a trade happened.

The node sends replies and stream entries only after the batch that holds them is durable. A host that stalls
the batch's sync therefore holds a trade that nobody outside the node has seen. The host can let the sync finish,
or it can kill the node. In the second case the restarted log never had the trade (`docs/security-model.md`). A
hold of 5 s or less does not raise `log_sync_held`. Once a batch's sync is held past 5 s, the node accepts no further request and
raises the Critical alert `log_sync_held`. While the hold lasts, every client sees its replies and the new stream
entries stall. A kill is a restart.

This module measures what the operator gains from that choice, for one hold length `hold` and one lag `lag`
between the venues and the engine's index. At a time `t`, the operator opens a position at the engine's index,
which lags the venues by `lag`. It opens the position in the direction in which the venues have already moved,
`d = sign(x[t] - x[t - lag])`. A flat move counts as upward. The entry price is `x[t - lag]`. The operator then
holds the sync for `hold`.

When the sync is released, the position closes at the best index that the operator can show at that time. That
is the most favourable value of `x[t + hold - lag .. t + hold]`. If that result is a loss, the operator kills the
node instead, and the trade never happened. Without the option to kill, the same trade keeps its loss. What the
hold adds is therefore the loss that it avoids, which is the mean of `max(-committed, 0)`.

A hold no longer than the lag never needs a kill. The close's window then still contains the index at time `t`,
where the position is already in the money. The profit fee takes 10% of a positive result, and a loss pays no
fee.

The module measures only this option. `model/hourly.py` runs it on each sampled hour, and `model/report.py`
turns the results into dollars.
"""

import numpy as np

from model.paths import window_max, window_min

PROFIT_FEE = 0.10


def option(x: np.ndarray, starts: np.ndarray, lag: int, hold: int) -> dict:
    """Returns the result of the trade at each start time, as a dictionary of arrays with one entry for each start.

    `x` is the log index on the grid. `starts`, `lag` and `hold` are in grid steps. The results are in log terms
    for one unit of size, after the profit fee. The entries are:
    - `held`: the result of the operator with the option to kill;
    - `without`: the result of the same trade without that option, which bears its loss;
    - `now`: the result if the operator closes at once, at the best index of the last `lag` steps, with no hold;
    - `kill`: whether the operator kills the node, which is when the committed trade loses."""
    entry = x[starts - lag]
    d = np.where(x[starts] >= entry, 1.0, -1.0)
    hi_now, lo_now = window_max(x, lag)[starts - lag], window_min(x, lag)[starts - lag]
    end = starts + hold
    hi_end, lo_end = window_max(x, lag)[end - lag], window_min(x, lag)[end - lag]
    committed = np.where(d > 0, hi_end - entry, entry - lo_end)
    kill = committed < 0
    won = (1 - PROFIT_FEE) * np.maximum(committed, 0.0)
    return {
        "held": won,
        "without": won + np.minimum(committed, 0.0),
        "now": (1 - PROFIT_FEE) * np.where(d > 0, hi_now - entry, entry - lo_now),
        "kill": kill,
    }

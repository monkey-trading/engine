"""The automatic stress level's fast-move trigger, as `crates/core/src/stress.rs` applies it.

A stress level widens spreads. The operator's attacks pay the minimum spread of the current level when they
trade, so the study needs the level at each moment of a sampled hour.

The trigger's reading is the largest move from the lowest or the highest mid of the trailing window to the
current mid. The window is `stress_move_window_ms`, which is 60 s at genesis. The engine stores the window as
buckets, each a tenth of the window long, and a bucket counts until all of it has left the window. The window
therefore reaches back up to a tenth of its length further. `WINDOW_S` is the window plus half of a bucket, the
average of that range.

The automatic level rises at once to the highest level whose trigger the reading meets. It steps down only when
the cooldown, 300 s at genesis, has passed since the level last changed.

The module does not model the other triggers. It leaves out the utilisation trigger, because the modelled
operator keeps the house's exposure under the level-1 share of its cap. It leaves out the divergence trigger,
because the historical sample has Coinbase's trades but not Kraken's book. The live recording's divergence stays
far below the trigger (`results/calibration.json`). It also does not model the house loss trigger, which applies
in protocol version `V62` and later.
"""

import numpy as np

from model.paths import window_max, window_min

# The length of the move window in seconds: the genesis window of 60 s plus half of a bucket.
WINDOW_S = 63.0
# The cooldown in seconds before the automatic level steps down.
COOLDOWN_S = 300.0
# The move readings in bps at which levels 1 and 2 trigger, from `config/production-genesis.toml`.
MOVE_BPS = (75, 200)
# Each level's minimum spread in bps. The first tier of the size spreads is 0, so the levels' size-spread multiplier
# adds nothing.
MIN_SPREAD_BPS = (0, 2, 10)


def move_reading_bps(x: np.ndarray, step_s: float) -> np.ndarray:
    """Returns the reading at each step of the grid `x`, which is the largest move to that step from the trailing
    window's lowest or highest value, in bps. A step before a whole window has passed reads the window that it
    has."""
    w = int(round(WINDOW_S / step_s))
    pad = np.concatenate([np.full(w, x[0]), x])
    low = window_min(pad, w)[: len(x)]
    high = window_max(pad, w)[: len(x)]
    return np.maximum(np.expm1(x - low), -np.expm1(x - high)) * 1e4


def levels(x: np.ndarray, step_s: float, move_bps=MOVE_BPS, cooldown_s: float = COOLDOWN_S) -> np.ndarray:
    """Returns the automatic level at each step. The level rises at once to the highest level whose `move_bps`
    threshold the reading meets. It steps down only when `cooldown_s` seconds have passed since its last change."""
    reading = move_reading_bps(x, step_s)
    target = np.zeros(len(x), dtype=np.int64)
    for k, threshold in enumerate(move_bps, start=1):
        target[reading >= threshold] = k
    out = np.empty(len(x), dtype=np.int64)
    level, since = 0, -np.inf
    cooldown = cooldown_s / step_s
    for i, t in enumerate(target):
        if t > level or (t < level and i - since >= cooldown):
            level, since = int(t), i
        out[i] = level
    return out


def min_spread(x: np.ndarray, step_s: float) -> np.ndarray:
    """Returns the minimum spread at each step, as a fraction of the mid, from the automatic level."""
    return np.asarray(MIN_SPREAD_BPS, dtype=float)[levels(x, step_s)] / 1e4

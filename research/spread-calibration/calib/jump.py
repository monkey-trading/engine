"""Adds a jump trigger to the stress levels. The trigger raises the level when a move within one second reaches `JUMP_BPS`.

The genesis triggers read a move over one minute, at 75 and 200 bps. A latency trader's few seconds
never reach those moves. This variant also raises the market to level 2, which has a minimum spread of
10 bps, whenever the market's index has moved `JUMP_BPS` within one second. The same cooldown of 300 s
holds the level. The fill that closes a position opened on a jump that the trader saw coming therefore
pays the level-2 spread, as does every other fill in a fast market.

This module does not decide the genesis levels. It only takes the higher of those levels and its own.
"""

import numpy as np

JUMP_BPS = 20
COOLDOWN_S = 300.0
MIN_SPREAD_BPS = (0, 2, 10)  # the minimum spread in basis points at stress levels 0, 1 and 2


def with_jump(genesis_levels, jump_bps: float = JUMP_BPS):
    """Returns a function `min_spread(x, step_s)` that gives the higher of the genesis level and the jump trigger's.

    `genesis_levels(x, step_s)` is the function that gives the genesis stress level, 0, 1 or 2, at each
    point of the log-price path `x`. The returned function gives the minimum spread as a fraction of the
    mid, for each point of `x`. `step_s` is the path's step in seconds.
    """

    def min_spread(x: np.ndarray, step_s: float) -> np.ndarray:
        base = genesis_levels(x, step_s)
        k = max(1, int(round(1.0 / step_s)))
        jump = np.zeros(len(x), dtype=bool)
        jump[k:] = np.abs(np.expm1(x[k:] - x[:-k])) * 1e4 >= jump_bps
        cooldown = COOLDOWN_S / step_s
        out = np.empty(len(x), dtype=np.int64)
        held_until = -np.inf
        for i in range(len(x)):
            if jump[i]:
                held_until = i + cooldown
            out[i] = max(base[i], 2 if i < held_until else 0)
        return np.asarray(MIN_SPREAD_BPS, dtype=float)[out] / 1e4

    return min_spread

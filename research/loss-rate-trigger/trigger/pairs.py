"""This module measures paired positions across unpriced spells, under a loss-rate trigger.

The causal rule is that of the rogue-operator study (`research/rogue-operator/model/unprice.py`). An operator holds a
pair, which is a long in one account and a short of the same notional in another. The operator unprices the market once
the venues have moved by `TRIGGER` in the last 5 seconds. The move counts from the engine's index, which is `LAG_S`
earlier. The operator prices the market again as soon as the move pays its target, or after `SPELL_S`.

The losing leg is then closed out past its balance, and the loss beyond the balance is bad debt. The winning leg closes
for its profit less the fee. Per unit of notional on each side, let `m` be the margin, `f` the fee, `s` the spread of
each fill, and `c` the cost of the opening fills. The payoff is:

    payoff = (1 - f) * (J - s) - min(J + s, m) - c

The `owner_unprice` stage of `research/spread-calibration` ran the rule at the calibrated first tiers, with the measure
in `calib/unprice.py`. Each fill paid its market's first tier `s1`, and the pair was split across accounts that each
stayed within their first band. The stage used tier 3's fee of 8%, among other fees, and $50M on each side. It opened a
pair before each spell, at the stress level of that time.

This module differs in three ways. First, every fill pays the engine's spread at its stress level, which is
`min_spread + multiplier * s1` (`crates/core/src/execution/mod.rs`). The spread-calibration study added only the level's
minimum. The level is that of the fast-move trigger (`stress.rs`, with the genesis's values), or level 2 while the loss
trigger is raised.

Second, the operator may open its pairs ahead, at level 0. A crash's raised levels then reach only the closes.

Third, at a raised level the operator derives the rule's target again from the costs of that level. A spell therefore
still runs when the venues move far enough.

This module does not compute the loss trigger's reading. `trigger/windows.py` does that."""

from dataclasses import dataclass

import numpy as np

TRIGGER = 0.004  # The move that unprices the market, which is 40 basis points in 5 seconds.
TRIGGER_WINDOW_S = 5.0
SPELL_S = 300.0
LAG_S = 3.0
TARGET_OVER_BREAKEVEN = 0.003
MARGIN = 0.01  # The margin of BTC-USD and ETH-USD, which is 1%.
FEE = 0.08  # Tier 3's fee past the curve, which is the least that a pair's winning leg pays.
NOTIONAL = 50e6  # The notional in US dollars on each side of a pair, as the rogue-operator study sizes it.
# The genesis's stress levels, each as a pair of the minimum spread and the size multiplier. `MOVE_BPS` holds the
# fast-move triggers of levels 1 and 2, in basis points over the window.
LEVELS = ((0.0, 1.0), (2e-4, 2.0), (10e-4, 4.0))
MOVE_BPS = (75, 200)
MOVE_WINDOW_S = 63.0
COOLDOWN_S = 300.0


def spread(level: int, s1: float) -> float:
    """Returns the spread of one fill at stress `level`, for a slice in the first band `s1`."""
    lo, mult = LEVELS[level]
    return lo + mult * s1


def move_levels(x: np.ndarray, step_s: float) -> np.ndarray:
    """Returns the level of the fast-move trigger at each second, computed in the way of `research/rogue-operator/model/stress.py`."""
    every = int(round(1.0 / step_s))
    p = x[::every]
    w = int(MOVE_WINDOW_S)
    pad = np.concatenate([np.full(w, p[0]), p])
    win = np.lib.stride_tricks.sliding_window_view(pad, w + 1)[: len(p)]
    reading = np.maximum(np.expm1(p - win.min(axis=1)), -np.expm1(p - win.max(axis=1))) * 1e4
    target = np.zeros(len(p), dtype=np.int64)
    for k, threshold in enumerate(MOVE_BPS, start=1):
        target[reading >= threshold] = k
    out = np.empty(len(p), dtype=np.int64)
    level, since = 0, -np.inf
    for i, t in enumerate(target):
        if t > level or (t < level and i - since >= COOLDOWN_S):
            level, since = int(t), i
        out[i] = level
    return out


@dataclass
class Spell:
    start: int  # The grid step at which the spell unprices the market.
    stop: int  # The grid step at which the spell prices the market again.
    move: float  # The move, as a fraction, at the grid step where the market prices again.
    payoff: float  # The pair's payoff, per unit of notional on each side.
    bad_debt: float  # The house's bad debt, per unit of notional on each side.
    level: int  # The highest stress level that the spell's fills paid.


def breakeven(open_level: int, close_level: int, s1: float, fee: float = FEE, margin: float | None = None) -> float:
    """Returns the move that a spell needs in order to pay.

    The pair opens at the spreads of `open_level` and closes at the spreads of `close_level`. The margin is `margin`, or
    the module's `MARGIN` when it is not given."""
    margin = MARGIN if margin is None else margin
    s = spread(close_level, s1)
    return (margin + 2 * spread(open_level, s1)) / (1 - fee) + s


def run_spell(x: np.ndarray, i: int, step_s: float, s1: float, open_level: int, forced: int | None, priced_at: int | None = None,
              fee: float = FEE, margin: float | None = None) -> Spell:
    """Returns the spell that starts at step `i`. The pair opens at the spreads of `open_level`.

    The operator prices the market again at its target, or after `SPELL_S`. `forced` is the loss trigger's level, and
    the closes pay at least that level. Without it, the closes pay the level that the move itself reads as, as the
    spread-calibration study does.

    The move counts from the engine's index, which is `LAG_S` earlier, as the rogue-operator study's rule has it. When
    `priced_at` is given, it is the step at which the market last priced again, and the move counts from that step at the
    earliest. A spell that starts within `LAG_S` of the end of the last spell therefore cannot count a move that the index
    already showed."""
    margin = MARGIN if margin is None else margin
    lag = int(round(LAG_S / step_s))
    base = x[i - lag if priced_at is None else max(i - lag, priced_at)]
    path = np.abs(np.expm1(x[i : i + int(round(SPELL_S / step_s)) + 1] - base))
    if forced is None:
        target = margin / (1 - fee) + TARGET_OVER_BREAKEVEN
    else:
        target = breakeven(open_level, forced, s1, fee, margin) + TARGET_OVER_BREAKEVEN
    hit = np.flatnonzero(path >= target)
    stop = int(hit[0]) if len(hit) else len(path) - 1
    move = float(path[stop])
    read = 2 if move * 1e4 >= MOVE_BPS[1] else 1 if move * 1e4 >= MOVE_BPS[0] else 0
    close_level = max(read, forced or 0)
    s_open, s_close = spread(open_level, s1), spread(close_level, s1)
    payoff = (1 - fee) * (move - s_close) - min(move + s_close, margin) - 2 * s_open
    bad = max(move + s_close + s_open - margin, 0.0)
    return Spell(i, i + stop, move, payoff, bad, max(open_level, close_level))


def fired_steps(x: np.ndarray, start: int, stop: int, step_s: float) -> np.ndarray:
    """Returns the steps in [start, stop) at which the move over the last `TRIGGER_WINDOW_S` seconds reaches `TRIGGER`."""
    w = int(round(TRIGGER_WINDOW_S / step_s))
    return np.flatnonzero(np.abs(np.expm1(x[start:stop] - x[start - w : stop - w])) >= TRIGGER) + start

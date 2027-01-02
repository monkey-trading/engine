"""Unpricing a market across a move, so that the operator's paired positions skip their close-out.

A production market needs both of its venues to be fresh. A host that holds one venue's stream past `max_delay`
therefore leaves the market with no price. Nothing fills, and no close-out runs, until the host lets the stream
through. Nothing limits how long that lasts.

An operator can hold a pair of positions. One account is long, and another account is short the same notional.
That leaves the house's net exposure, and so its caps, untouched. The operator unprices the market as a fast move
starts, and prices it again once the move has run. The pair's losing leg is then closed out at the new index, past
its balance. The loss beyond the balance is the house's, because of negative balance protection. The winning leg
closes for its profit, less the profit fee.

Per unit of notional on one side, let `m` be the margin rate and `J` be the move at the repricing. The margin rate
is 1% for BTC-USD and ETH-USD below $2M, and 10% for SOL-USD. The pair then pays

    pair = 0.9 * (J - s) - min(J + s, m)

where `s` is the minimum spread of the stress level that both closes pay once the move reads as fast. It is 2 bps
at a reading of 75 bps, and 10 bps at a reading of 200 bps. The pair pays once `J` passes about `m / 0.9`, which
is 1.1% at 100x. Opening the pair pays the stress level's minimum spread on both legs, at the market's level at
that time (`model/stress.py`). In a crash, this makes each new pair cost money.

Any trader who holds a pair when the market goes unpriced across a move profits in the same way. A quiet venue can
leave a market with no price. The operator chooses when.

There are two measures for each hour, in units of notional on one side, for an unpriced spell of at most `spell`
seconds:
- `best`: the hour's single best spell, with its start and length chosen in hindsight;
- `causal`: the operator unprices the market once the venues have moved by `trigger` over the last 5 s. It counts
  the move from the engine's last index, which is `lag` earlier. It prices the market again as soon as the move
  reaches the target, which is `margin / (1 - PROFIT_FEE) + TARGET_OVER_BREAKEVEN`, or at the end of the spell,
  whatever the move is then.

The module does not run the attack over the year. `model/hourly.py` runs it for each hour.
"""

import numpy as np

from model.paths import window_max, window_min

# The share of a winning result that the profit fee takes.
PROFIT_FEE = 0.10
# The move, as a fraction of the price, by which the causal rule's target exceeds the break-even move.
TARGET_OVER_BREAKEVEN = 0.003
# The window in seconds over which the causal rule measures the venues' move against its trigger.
TRIGGER_WINDOW_S = 5.0


def spread_at(move: np.ndarray) -> np.ndarray:
    """Returns the minimum spread, as a fraction of the mid, of the stress level that a move reads as. The spread is
    10 bps for a move of at least 200 bps, 2 bps for a move of at least 75 bps, and none below that."""
    move_bps = move * 1e4
    return np.where(move_bps >= 200, 10e-4, np.where(move_bps >= 75, 2e-4, 0.0))


def pair_payoff(move: np.ndarray, margin: float) -> np.ndarray:
    """Returns the payoff of a pair for each unit of notional on one side, at the given `margin` rate, for each
    move in `move`. The function uses the size of the move, whichever way it goes."""
    move = np.abs(np.asarray(move, dtype=float))
    s = spread_at(move)
    return (1 - PROFIT_FEE) * (move - s) - np.minimum(move + s, margin)


def best_spell(x: np.ndarray, start: int, length: int, spell: int, margin: float, open_cost: np.ndarray | None = None) -> tuple[float, int]:
    """Returns the payoff of the hour's best single spell and its start step, chosen in hindsight. The function
    subtracts `open_cost[i]` from the payoff of a spell that starts at `i`. That is what opening the pair just
    before the spell pays. The payoff returned is 0 when no spell pays. The hour runs from step `start` for
    `length` steps, and a spell lasts up to `spell` steps."""
    # A spell must end inside the grid, so the last starts of the hour drop out when the spell is long.
    hi = window_max(x, spell)[start : start + length]
    lo = window_min(x, spell)[start : start + length]
    base = x[start : start + len(hi)]
    move = np.maximum(np.expm1(hi - base), -np.expm1(lo - base))
    pay = pair_payoff(move, margin)
    if open_cost is not None:
        pay = pay - open_cost[start : start + len(hi)]
    i = int(np.argmax(pay))
    return float(max(pay[i], 0.0)), start + i


def causal_spells(x: np.ndarray, start: int, length: int, step_s: float, spell: int, lag: int, margin: float, trigger: float,
                  open_cost: np.ndarray | None = None) -> dict:
    """Returns the total result of the spells that the causal rule starts in the hour, one after another.

    Each spell first opens a new pair, which pays `open_cost` at that moment, because the last spell closed out
    its pair's losing leg. The dictionary has these keys:
    - `payoff`: the total payoff of the spells, less the opening costs;
    - `spells`: the number of spells;
    - `unpriced_s`: the seconds that the market is unpriced, which for each spell is the steps from its trigger to
      its end plus `lag`;
    - `paying`: the number of spells with a positive payoff.

    A spell ends when the move from the base index reaches the target of `margin / (1 - PROFIT_FEE)` plus
    `TARGET_OVER_BREAKEVEN`, or after `spell` steps. The next spell can start at the first trigger after the
    previous spell ends."""
    w = int(round(TRIGGER_WINDOW_S / step_s))
    target = margin / (1 - PROFIT_FEE) + TARGET_OVER_BREAKEVEN
    end = start + length
    fired = np.flatnonzero(np.abs(np.expm1(x[start:end] - x[start - w : end - w])) >= trigger) + start
    payoffs, seconds = [], 0.0
    k = 0
    while k < len(fired):
        i = int(fired[k])
        base = x[i - lag]
        path = np.abs(np.expm1(x[i : i + spell + 1] - base))
        hit = np.flatnonzero(path >= target)
        stop = int(hit[0]) if len(hit) else len(path) - 1
        cost = 0.0 if open_cost is None else float(open_cost[i])
        payoffs.append(float(pair_payoff(path[stop], margin)) - cost)
        seconds += (stop + lag) * step_s
        k = int(np.searchsorted(fired, i + stop + 1))
    return {"payoff": float(np.sum(payoffs)), "spells": len(payoffs), "unpriced_s": seconds,
            "paying": int(np.sum(np.array(payoffs) > 0)) if payoffs else 0}

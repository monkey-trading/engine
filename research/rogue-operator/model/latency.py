"""Latency arbitrage: the operator trading its own accounts against an index that it holds back.

The host can hold every venue's stream back by up to `max_delay`, and it can set the clock so that the held
quotes still look fresh. The engine's index can then run up to `max_delay + max_age_ms` behind the venues, while
the host sees the venues live. That is 3 s at the production values (`docs/security-model.md`). At each decision
the operator therefore knows the engine's next `lag` seconds of index exactly. It trades a position of `-1`, `0`
or `+1` units of its size against that index.

The policy is a receding-horizon dynamic programme. At each decision, it solves for the best path of positions
over the index that it knows, given the spread that each fill pays. It then takes the first step of that path.
With no spread, the best step is the sign of the next move. The operator then collects the index's whole
variation at its decision interval, and a lag beyond one interval adds nothing. A spread makes the lag matter,
because only moves larger than the round trip pay.

Costs, for each unit traded, are a share of the mid. They are the sum of these parts:
- the minimum spread of the current stress level (`model/stress.py`);
- an optional extra spread, which the parameter sweep varies;
- for an account that does not launder its toxicity score, the 3 bps of the top toxicity tier.

The size spread is zero below the first tier. An operator stays under the first tier with one account for each $2M of
position in BTC-USD. The profit fee takes 10% of each position's positive realised profit and loss, including the
spreads. Losses pay no fee.

This module measures one operator's result for one hour. `model/hourly.py` runs it over the configurations, and
`model/report.py` totals it over the year.
"""

import numpy as np

from model import stress as stress_model

# The positions that the operator can hold, in units of its size: short, flat and long.
STATES = np.array([-1.0, 0.0, 1.0])
# The units traded in a move from position `i` to position `j` of `STATES`.
TRADE = np.abs(STATES[:, None] - STATES[None, :])
# The spread in bps of the top toxicity tier, which an account that does not launder its score pays on each fill.
TOXIC_TIER_BPS = 3
# The share of each position's positive result that the profit fee takes.
PROFIT_FEE = 0.10


def policy(r: np.ndarray, c: np.ndarray, horizon: int) -> np.ndarray:
    """Returns one position for each return in `r`, from the receding-horizon policy that knows `horizon` returns
    ahead. At decision `k` the policy knows `r[k] .. r[k + horizon - 1]`, and each fill pays `c[k]` for each unit
    traded. The operator starts flat. The function returns all zeros when `horizon` is below 1."""
    k = len(r)
    if horizon < 1:
        return np.zeros(k)
    rp = np.concatenate([r, np.zeros(horizon)])
    cp = np.concatenate([c, np.full(horizon, c[-1] if len(c) else 0.0)])
    value = np.zeros((k, 3))
    for j in range(horizon - 1, 0, -1):
        rj, cj = rp[j : j + k], cp[j : j + k]
        cand = value[:, None, :] + STATES[None, None, :] * rj[:, None, None] - cj[:, None, None] * TRADE[None, :, :]
        value = cand.max(axis=2)
    cand = value[:, None, :] + STATES[None, None, :] * r[:, None, None] - c[:, None, None] * TRADE[None, :, :]
    # The best next position for each decision and each current position.
    action = cand.argmax(axis=2)
    # The index of the flat position in `STATES`, where the operator starts.
    state = 1
    out = np.empty(k)
    for i in range(k):
        state = action[i, state]
        out[i] = STATES[state]
    return out


def settle(pos: np.ndarray, r: np.ndarray, c: np.ndarray, fee: float = PROFIT_FEE) -> dict:
    """Returns the realised profit and loss for each unit of size, as a dictionary. A position's result is its
    moves less the spreads that it paid opening and closing. The profit fee applies to each positive result.

    `pos`, `r` and `c` are the positions, the returns and the spreads of each decision. The keys are:
    - `pnl`: the total of the results less the fee;
    - `gross`: the moves of all positions before any spread;
    - `spread`: the spreads that the positions paid;
    - `fee`: the profit fee;
    - `positions`: the number of positions opened;
    - `units_traded`: the units that the operator traded, counting the opening from flat and the closing to flat;
    - `win_share`: the share of the positions with a positive result, or 0 when there are none."""
    prev = np.concatenate([[0.0], pos[:-1]])
    nxt = np.concatenate([pos[1:], [0.0]])
    gross = float((pos * r).sum())
    opened = (pos != 0) & (pos != prev)
    starts = np.flatnonzero(opened)
    ends = np.flatnonzero((pos != 0) & (nxt != pos)) + 1
    step = pos * r - c * np.abs(pos) * opened
    closing = (pos != 0) & (nxt != pos)
    step -= np.where(closing, np.abs(pos) * np.concatenate([c[1:], [c[-1]]]), 0.0)
    csum = np.concatenate([[0.0], np.cumsum(step)])
    results = csum[ends] - csum[starts]
    fees = fee * results[results > 0].sum()
    spread = gross - float(step.sum())
    return {
        "pnl": float(results.sum() - fees),
        "gross": gross,
        "spread": spread,
        "fee": float(fees),
        "positions": int(len(starts)),
        "units_traded": float(np.abs(np.diff(np.concatenate([[0.0], pos, [0.0]]))).sum()),
        "win_share": float((results > 0).mean()) if len(results) else 0.0,
    }


def arbitrage(x: np.ndarray, step_s: float, lead: int, decide_s: float, lag_s: float, extra_bps: float = 0.0,
              launder: bool = True, stress: bool = True) -> dict:
    """Returns the operator's result for each unit of size, from `settle`, over the hour that starts at step `lead`.

    `x` is the log index on a grid of `step_s` seconds, and `decide_s` is the decision interval. `lag_s` is the
    time by which the engine's index lags the venues. The operator decides from the whole of `x`, but `settle`
    counts only the decisions inside the hour. `extra_bps` is an extra spread on every fill. Without `launder`, the
    fills also pay the spread of the top toxicity tier. Without `stress`, the fills do not pay the stress levels'
    minimum spread."""
    every = int(round(decide_s / step_s))
    e = x[::every]
    r = np.diff(e)
    c = np.full(len(r), extra_bps / 1e4)
    if stress:
        c += stress_model.min_spread(e, decide_s)[:-1]
    if not launder:
        c += TOXIC_TIER_BPS / 1e4
    pos = policy(r, c, int(np.floor(lag_s / decide_s + 1e-9)))
    lo = lead // every
    hi = lo + int(round(3600 / decide_s))
    return settle(pos[lo:hi], r[lo:hi], c[lo:hi])

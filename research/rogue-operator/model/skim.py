"""Skimming client fills and censoring closes: the house's profit from choosing when each fill prices.

The host holds the index up to `lag` behind the venues. It also decides when each client request reaches the
sequencer, up to `delay` after the request arrived. A client order that arrives at `a` can therefore fill at the
index of any moment from `a - lag` to `a + delay`. The operator sees the venues live, so it picks the moment that
is worst for the client. That is the highest index in the window for a buy, and the lowest for a sell.

The house is the counterparty of the client. The client's loss against the index at its arrival is therefore the
house's profit. In protocol version `V47` and later, while operator rotation is on, the operator receives a fifth of
the distributions, so the profit is the operator's profit too.

There are three measures of what this is worth. Each is for one fill, in log terms, which for small moves is a
fraction of the fill's notional. `model/hourly.py` reports them in bps. Each is measured against the index at the
fill's arrival. That is what the fill gets from an honest node, give or take the node's delivery latency. The
measures are:
- `bound`: every order gets the worst index in its own window. This is an upper limit, because the index is one
  path, and moving it forward for one order moves it for the next.
- `sequenced`: orders keep their arrival order, and the index only moves forward. Each order's moment is therefore
  at or after the moment of the order before it. The function `schedule` finds the best such assignment exactly,
  by dynamic programming over the moments. The operator could do better by reordering clients, so this measure is
  achievable, but it is not the most that the operator can take.
- `causal`: the operator cannot know the window's worst moment until the window has passed, when the delay is
  longer than the lag. It therefore waits the whole delay, and takes the worst index of the last `lag`. With
  `delay = 0` this is `bound` for that order. A martingale index yields no profit from waiting beyond the lag.
  Momentum would.

`arrivals` draws the times and sides of client orders. This module does not decide the flow or the sizes of the
orders, which `model/flow.py` does.
"""

import numpy as np

from model.paths import window_max, window_min


def arrivals(rng, rate_per_s: float, start: int, length: int, step_s: float):
    """Returns the grid steps of the arrivals, sorted, and their sides, as two arrays. A side is +1 for a buy and -1
    for a sell, each with probability one half. The number of arrivals is Poisson, with a mean of `rate_per_s`
    times the `length` steps of `step_s` seconds. Each arrival is at a step drawn uniformly from
    `[start, start + length)`, so two arrivals can share a step."""
    n = rng.poisson(rate_per_s * length * step_s)
    at = np.sort(rng.integers(start, start + length, size=n))
    side = np.where(rng.random(n) < 0.5, 1.0, -1.0)
    return at, side


def bound(x: np.ndarray, at: np.ndarray, side: np.ndarray, lag: int, delay: int) -> np.ndarray:
    """Returns the profit of each order in log terms, for each unit of its size. The profit is for the case where the
    order alone chooses its moment in `[a - lag, a + delay]`, and `a` is the order's arrival step."""
    w = lag + delay
    hi = window_max(x, w)[at - lag]
    lo = window_min(x, w)[at - lag]
    return np.where(side > 0, hi - x[at], x[at] - lo)


def causal(x: np.ndarray, at: np.ndarray, side: np.ndarray, lag: int, delay: int) -> np.ndarray:
    """Returns the profit of each order in log terms, for each unit of its size. The order executes at step
    `a + delay`, at the worst index of the window of `lag` steps before that step, including the window's first
    and last step."""
    end = at + delay
    hi = window_max(x, lag)[end - lag]
    lo = window_min(x, lag)[end - lag]
    return np.where(side > 0, hi - x[at], x[at] - lo)


def schedule(x: np.ndarray, at: np.ndarray, side: np.ndarray, size: np.ndarray, lag: int, delay: int) -> np.ndarray:
    """Returns the profit of each order in log terms, for each unit of its size, under the best monotone schedule.
    Order `i` fills at the moment `u_i`, with `a_i - lag <= u_i <= a_i + delay` and `u_i >= u_{i-1}`. The schedule
    maximises the total of the profits weighted by the order sizes `size`. The function returns an empty array when
    there are no orders."""
    n = len(at)
    if n == 0:
        return np.zeros(0)
    w = lag + delay + 1
    slot = np.arange(w)
    # `best[j]` is the best total over the orders so far when the previous order's moment is at slot `j` of its
    # window. `prev_lo` is the first moment of that window.
    prev_lo = None
    best = None
    # The slot of the previous order's moment that gives each order's best total, for each slot of the order.
    choice = np.empty((n, w), dtype=np.int64)
    for i in range(n):
        lo = at[i] - lag
        val = side[i] * size[i] * (x[lo : lo + w] - x[at[i]])
        if best is None:
            carry = np.zeros(w)
            choice[i] = -1
        else:
            shift = lo - prev_lo
            # For each moment of this order, the best total of the previous order at a moment at or before it, and
            # the slot that gives it.
            run = np.maximum.accumulate(best)
            running = np.maximum.accumulate(np.where(best >= run, slot, 0))
            idx = slot + shift
            inside = idx < w
            carry = np.where(inside, run[np.minimum(idx, w - 1)], run[-1])
            arg = np.where(inside, running[np.minimum(idx, w - 1)], running[-1])
            choice[i] = arg
        best = val + carry
        prev_lo = lo
    # Trace the schedule back from the best slot of the last order.
    slots = np.empty(n, dtype=np.int64)
    slots[-1] = int(np.argmax(best))
    for i in range(n - 1, 0, -1):
        slots[i - 1] = choice[i, slots[i]]
    moments = at - lag + slots
    return side * (x[moments] - x[at])

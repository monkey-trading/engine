"""Builds hourly price paths by a block bootstrap of historical weeks.

The simulation needs many price paths, and it has one history of hourly bars (`data/derived/hourly_bars.npz`).
This module builds each path from whole historical weeks, sampled in blocks of consecutive weeks so
that clusters of volatility survive. By default every market takes the same historical weeks. The path
then keeps the history's correlation between markets, its weekend and holiday gaps and its session
calendar. Returns are log returns, so `vol_scale` scales every move, including the gaps.

This module does not simulate trading. `model/simulate.py` runs the flow against the paths.
"""

from dataclasses import dataclass
from pathlib import Path

import numpy as np

CLOSED = np.iinfo(np.int32).min
WEEK = 168


@dataclass
class Paths:
    """Price levels for each path, hour and market, relative to 1.0 before the first hour."""

    open: np.ndarray
    high: np.ndarray
    low: np.ndarray
    close: np.ndarray
    is_open: np.ndarray  # True when the market has a bar in that hour.
    parkinson: np.ndarray  # The bar's Parkinson volatility, which is zero when the market is closed.
    fx: np.ndarray | None = None  # USD per unit of the quote currency, relative to 1.0 before the first hour. It is 1 for a USD market.


def load_bars(path: Path) -> tuple[np.ndarray, list[str]]:
    data = np.load(path)
    return data["bars"], [str(s) for s in data["symbols"]]


def sample_weeks(rng: np.random.Generator, n_paths: int, n_weeks: int, history_weeks: int, block: int) -> np.ndarray:
    """Returns an array of shape `(n_paths, n_weeks)` with the indices of historical weeks.

    Each path takes circular blocks of `block` consecutive weeks. A block that starts near the end of the
    history continues from its start.
    """
    blocks = -(-n_weeks // block)
    starts = rng.integers(0, history_weeks, size=(n_paths, blocks))
    weeks = (starts[:, :, None] + np.arange(block)) % history_weeks
    return weeks.reshape(n_paths, -1)[:, :n_weeks]


def drift_per_open_hour(bars: np.ndarray) -> np.ndarray:
    """Returns each market's mean log return per open hour over the whole history."""
    is_open = bars[..., 0] != CLOSED
    moves = np.where(is_open, bars[..., 0].astype(np.float64) + bars[..., 3], 0.0) / 1e6
    return moves.sum(axis=0) / is_open.sum(axis=0)


def _moves(bars: np.ndarray, weeks: np.ndarray, hours: int, drift: np.ndarray | None) -> tuple[np.ndarray, np.ndarray]:
    """Returns `(is_open, moves)` for the sampled weeks, for each path, hour and market.

    The moves are the log moves `(gap, high, low, close)`. The gap is the open against the previous close,
    and the other three are against the open. The drift is taken off the gap of every open hour.
    `weeks` has shape `(paths, n_weeks)`, or `(paths, n_weeks, markets)` to give each market its own
    weeks. The result is cut to the first `hours` hours.
    """
    n_markets = bars.shape[1]
    by_week = bars.reshape(-1, WEEK, n_markets, 4)
    if weeks.ndim == 2:
        sampled = by_week[weeks]  # (paths, n_weeks, WEEK, markets, 4)
    else:
        market = np.arange(n_markets)
        sampled = by_week[weeks[:, :, None, :], np.arange(WEEK)[None, None, :, None], market]
    sampled = sampled.reshape(weeks.shape[0], -1, n_markets, 4)[:, :hours]
    is_open = sampled[..., 0] != CLOSED
    moves = np.where(is_open[..., None], sampled, 0).astype(np.float64) / 1e6
    if drift is not None:
        moves[..., 0] -= np.where(is_open, drift, 0.0)
    return is_open, moves


def build(
    bars: np.ndarray,
    weeks: np.ndarray,
    hours: int,
    vol_scale: float = 1.0,
    drift: np.ndarray | None = None,
    own_weeks: np.ndarray | None = None,
    shared: np.ndarray | None = None,
) -> Paths:
    """Returns the price levels for the sampled weeks.

    `weeks` has shape `(paths, n_weeks)`, or `(paths, n_weeks, markets)` to give each market its own weeks.
    `drift` has one value for each market. It is taken off the gap of every open hour before `vol_scale`
    scales the moves. Taking it off the gap moves the whole bar, and it keeps the bar's open inside the
    bar's range.

    `own_weeks` has shape `(paths, n_weeks, markets)`, and `shared` has one value for each market. With
    both, market `m`'s moves are `shared[m]` times its moves in `weeks`, plus `sqrt(1 - shared[m]**2)`
    times its moves in its own weeks. The returns of such a market correlate `shared[m]` with the market
    that `weeks` gives the same history. Its sessions are those of `weeks`. A market with `shared` of 1 is
    unchanged.

    The gap and the close are mixed linearly, so their variance stays at the history's variance. The high
    and the low combine in quadrature, so the bar's range stays at the history's scale.
    """
    is_open, moves = _moves(bars, weeks, hours, drift)
    if own_weeks is not None:
        _, own = _moves(bars, own_weeks, hours, drift)
        own = np.where(is_open[..., None], own, 0.0)
        a = np.asarray(shared, dtype=np.float64)[None, None, :, None]
        b = np.sqrt(np.maximum(1.0 - a * a, 0.0))
        mixed = a * moves + b * own
        # The ranges combine in quadrature, keeping the bar's range at its history's scale, and
        # are widened where needed to contain the open and the close.
        mixed[..., 1] = np.maximum(np.sqrt((a[..., 0] * moves[..., 1]) ** 2 + (b[..., 0] * own[..., 1]) ** 2), np.maximum(mixed[..., 3], 0.0))
        mixed[..., 2] = np.minimum(-np.sqrt((a[..., 0] * moves[..., 2]) ** 2 + (b[..., 0] * own[..., 2]) ** 2), np.minimum(mixed[..., 3], 0.0))
        moves = mixed
    moves *= vol_scale
    gap, hi, lo, cl = moves[..., 0], moves[..., 1], moves[..., 2], moves[..., 3]
    log_close = np.cumsum(gap + cl, axis=1)
    prev_close = np.concatenate([np.zeros_like(log_close[:, :1]), log_close[:, :-1]], axis=1)
    log_open = prev_close + gap
    parkinson = np.where(is_open, (hi - lo) / np.sqrt(4 * np.log(2)), 0.0)
    return Paths(
        open=np.exp(log_open),
        high=np.exp(log_open + hi),
        low=np.exp(log_open + lo),
        close=np.exp(log_close),
        is_open=is_open,
        parkinson=parkinson,
    )


def select(paths: Paths, columns: np.ndarray, fx_columns: np.ndarray, fx_invert: np.ndarray) -> Paths:
    """Returns the markets at `columns` of `paths`, each with its FX path.

    A market's FX path is the close of its FX column, which is USD per unit of EUR or GBP. For yen it is
    the reciprocal of the close, because the column is USD-JPY. For a USD market, whose column is -1, it
    is 1.
    """
    fx = np.ones(paths.close.shape[:2] + (len(columns),))
    for i, (col, invert) in enumerate(zip(fx_columns, fx_invert)):
        if col >= 0:
            fx[..., i] = 1.0 / paths.close[..., col] if invert else paths.close[..., col]
    pick = lambda a: a[..., columns]  # noqa: E731
    return Paths(pick(paths.open), pick(paths.high), pick(paths.low), pick(paths.close), pick(paths.is_open), pick(paths.parkinson), fx)


def next_open_hour(is_open: np.ndarray) -> np.ndarray:
    """Returns an int array of shape `(paths, hours + 1, markets)` with the first open hour at or after each hour.

    The value is `hours` when the market does not open again within the path.
    """
    n_paths, hours, n_markets = is_open.shape
    out = np.full((n_paths, hours + 1, n_markets), hours, dtype=np.int32)
    for t in range(hours - 1, -1, -1):
        out[:, t] = np.where(is_open[:, t], t, out[:, t + 1])
    return out

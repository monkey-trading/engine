"""Simulates the trigger and the shortfall of a guaranteed stop on a market's recorded price path.

A stop is opened at the close of an open step, at a distance `d` from that price. The level is below the price
for a long position and above it for a short position. The simulation watches the stop until it triggers or the
hold ends.

The stop fills exactly at its level. Compared with closing the position at the market, it costs the house the
shortfall. The shortfall is the distance by which the market's price is past the level when the stop triggers,
as a share of the position's entry notional.

A step can trigger a stop in three ways. The simulation checks them in this order:

- **gap**: the step opens past the level. The shortfall is the distance of the open past the level.
- **jump**: the step is a jump step, and its low is past the level for a long stop or its high is past the
  level for a short stop. A jump step has a range of at least `tracks.JUMP_RANGES` times the market's median
  range. The move may have been continuous. The simulation nevertheless takes the whole excursion of the step
  as one tick, so the shortfall is an upper bound.
- **session**: the step crosses the level in an ordinary move. The index, read at its quotes, is then past the
  level by the overshoot of a random walk that is monitored at discrete times. The overshoot is
  `0.5826 sigma sqrt(dt)`, which is Siegmund's correction. Here `dt` is the 1 s that the price rules'
  `max_age_ms` allows between quotes. The sigma comes from the step's own range, scaled by the ratio that was
  measured on the crypto grids.

The simulation has three kinds of entry. The argument `mode` of `entries_for` selects one:

- `all`: every open step, held for up to `HOLD_DAYS`;
- `gap`: the last open step before each closure of 3 hours or more, held until the reopening;
- `earnings`: for the shares, the last session before each earnings release, held until the reopening.

An entry that is at most `HOLD_DAYS` from the end of the track is dropped in every mode, whatever the hold of
the mode is.

This module does not sum the results by week or price the premium. `stops.py` and `premium.py` do.
"""

from dataclasses import dataclass

import numpy as np

from gstops.tracks import JUMP_RANGES, Track

HOLD_DAYS = 5.0  # The longest time, in days, that a stop of the `all` mode is held. It is also the distance from the end of the track within which an entry is dropped.
SIEGMUND = 0.5826  # Siegmund's correction for the overshoot of a discretely monitored random walk.
QUOTE_GAP_S = 1.0  # The time, in seconds, between the quotes that read the index.
RHO_1S = 0.5814  # The ratio of the crypto grids' measured 1-second move to the Brownian scaling, from spread-calibration lag_moves.json.
# The distances that the study prices, as fractions of the entry price, from 5 bps to 10%.
DISTANCES = np.array([0.0005, 0.001, 0.002, 0.003, 0.005, 0.0075, 0.01, 0.0125, 0.015, 0.0175, 0.02, 0.025, 0.03, 0.04, 0.05, 0.075, 0.10])
GAP, JUMP, SESSION = 1, 2, 3  # The codes in `Result.cause` for the three ways a step can trigger a stop.


@dataclass
class Result:
    """The outcome of `simulate` for each entry and each distance."""

    entries: np.ndarray       # The step index of each entry.
    shortfall: np.ndarray     # Shape (entries, distances). The shortfall as a share of entry notional, 0 when the stop did not trigger.
    cause: np.ndarray         # Shape (entries, distances). 0 when the stop did not trigger, otherwise `GAP`, `JUMP` or `SESSION`.
    days: np.ndarray          # Shape (entries, distances). The days that the stop was held, until its trigger or the end of the hold.


def sigma_steps(track: Track) -> np.ndarray:
    """Returns the Parkinson sigma, in log terms, of each open step, and NaN for a closed step.

    A sigma below the median of the market's positive sigmas is raised to that median. Every open step therefore
    has a positive sigma, including a flat step.
    """
    rng = np.where(track.is_open, track.high - track.low, np.nan)
    sigma = rng / np.sqrt(4 * np.log(2))
    median = np.nanmedian(np.where(sigma > 0, sigma, np.nan))
    return np.where(np.isfinite(sigma), np.maximum(sigma, median), np.nan)


def overshoot(track: Track) -> np.ndarray:
    """Returns the expected log overshoot of a crossing in each step, at the quote interval `QUOTE_GAP_S`."""
    per_second = sigma_steps(track) / np.sqrt(track.session_hours * 3600.0)
    return SIEGMUND * RHO_1S * per_second * np.sqrt(QUOTE_GAP_S)


def jump_steps(track: Track) -> np.ndarray:
    """Returns a flag for each step that is an open step with a range of at least `JUMP_RANGES` times the median range.

    The median is over the market's open steps that have a positive range. A bar's range is measured against its
    own open, so a gap is not part of it.
    """
    rng = np.where(track.is_open, track.high - track.low, np.nan)
    median = np.nanmedian(np.where(rng > 0, rng, np.nan))
    return np.where(np.isfinite(rng), rng >= JUMP_RANGES * median, False)


def entries_for(track: Track, mode: str) -> tuple[np.ndarray, np.ndarray]:
    """Returns the entry steps of `mode`, and the last step to which each entry is watched.

    The function raises `ValueError` for a `mode` other than `all`, `gap` and `earnings`.
    """
    n = len(track.t)
    horizon = int(round(HOLD_DAYS / track.step_days))
    open_steps = np.flatnonzero(track.is_open)
    open_steps = open_steps[open_steps + horizon < n]
    if mode == "all":
        return open_steps, open_steps + horizon
    nxt = np.full(n, -1)
    for k in np.flatnonzero(track.reopen >= 0):
        if track.kind[k] != "break":
            nxt[track.reopen[k]] = k
    if mode == "gap":
        sel = open_steps[nxt[open_steps] >= 0]
        return sel, nxt[sel]
    if mode == "earnings":
        sel = open_steps[nxt[open_steps] >= 0]
        sel = sel[track.earnings[nxt[sel]]]
        return sel, nxt[sel]
    raise ValueError(mode)


def simulate(track: Track, entries: np.ndarray, limit: np.ndarray, side: str, distances=DISTANCES, gap_only_last: bool = False) -> Result:
    """Returns the triggers and shortfalls of a stop on `side`, which is `long` or `short`, opened at each entry's close.

    The array `limit` holds the last step to which each entry is watched. When `gap_only_last` is true, a stop
    that is watched to a reopening triggers at that last step only through the gap, and not through a jump or a
    session move. A stop timed to a closure ends at the reopening and can only gap there.
    """
    sign = -1.0 if side == "long" else 1.0
    d = np.asarray(distances)
    level = np.log1p(-d) if side == "long" else np.log1p(d)       # The level in log terms, relative to the entry's close.
    notional_level = (1 - d) if side == "long" else (1 + d)       # The level as a share of the entry price.
    os_ = overshoot(track)
    jump = jump_steps(track)
    n_e, n_d = len(entries), len(d)
    alive = np.ones((n_e, n_d), dtype=bool)
    short = np.zeros((n_e, n_d))
    cause = np.zeros((n_e, n_d), dtype=np.int8)
    days = np.zeros((n_e, n_d))
    entry_t = track.t[entries] + track.step_days
    c0 = track.close[entries]
    max_j = int((limit - entries).max()) if n_e else 0
    for j in range(1, max_j + 1):
        k = np.minimum(entries + j, len(track.t) - 1)
        ok = (entries + j <= limit) & track.is_open[k]
        o, lo, hi = track.open[k] - c0, track.low[k] - c0, track.high[k] - c0
        extreme = lo if side == "long" else hi
        live = alive & ok[:, None]
        if side == "long":
            gap = live & (o[:, None] <= level)
            reach = live & ~gap & (extreme[:, None] <= level)
        else:
            gap = live & (o[:, None] >= level)
            reach = live & ~gap & (extreme[:, None] >= level)
        if gap_only_last:
            reach &= ~(entries + j == limit)[:, None]
        jmp = reach & jump[k][:, None]
        ses = reach & ~jmp
        px_gap = np.exp(o)[:, None]
        px_jmp = np.exp(extreme)[:, None]
        px_ses = np.exp(level[None, :] + sign * os_[k][:, None])
        for mask, px, code in ((gap, px_gap, GAP), (jmp, px_jmp, JUMP), (ses, px_ses, SESSION)):
            if mask.any():
                sf = sign * (px - notional_level[None, :])
                short[mask] = np.broadcast_to(sf, mask.shape)[mask]
                cause[mask] = code
        hit = gap | jmp | ses
        elapsed = np.maximum(track.t[k] + track.step_days / 2 - entry_t, 0.0)[:, None]
        days[hit] = np.broadcast_to(elapsed, hit.shape)[hit]
        alive &= ~hit
    held = np.maximum(track.t[np.minimum(limit, len(track.t) - 1)] + track.step_days - entry_t, 0.0)[:, None]
    days[alive] = np.broadcast_to(held, alive.shape)[alive]
    return Result(entries, short, cause, days)

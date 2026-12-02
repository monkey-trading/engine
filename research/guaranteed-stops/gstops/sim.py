"""A guaranteed stop's trigger and shortfall, on a market's recorded path.

A stop is opened at the close of an open step at distance `d` from that price (below it for a
long, above it for a short) and watched until it triggers or the hold ends. It fills exactly at
its level, so what it costs the house, against closing the position at the market, is the
shortfall: how far the market's price is past the level when the stop triggers, as a share of the
position's entry notional. Three triggers, in the order a step shows them:

- **gap**: the step opens past the level, so the shortfall is the open's distance past it;
- **jump**: the step's range is a jump step's (`tracks.JUMP_RANGES` times the market's median) and
  its low (high) is past the level. The move may have been continuous, so this takes the step's
  whole excursion as one tick: an upper bound;
- **session**: the step crosses the level in an ordinary move, and the index, read at its quotes,
  is past the level by the overshoot of a random walk's discrete monitoring, `0.5826 sigma
  sqrt(dt)` (Siegmund's correction), at the 1 s the price rules' `max_age_ms` allows between
  quotes, with the sigma of the step's own range and the crypto grids' measured ratio to that scaling.

Entries are every open step (`all`), the last open step before each closure of 3 hours or more
with the hold ending at the reopening (`gap`), and, for the shares, the session before each
earnings release (`earnings`). A hold in `all` lasts up to `HOLD_DAYS`.
"""

from dataclasses import dataclass

import numpy as np

from gstops.tracks import JUMP_RANGES, Track

HOLD_DAYS = 5.0
SIEGMUND = 0.5826
QUOTE_GAP_S = 1.0
RHO_1S = 0.5814  # the crypto grids' measured 1-second move over the Brownian scaling (spread-calibration lag_moves.json)
DISTANCES = np.array([0.0005, 0.001, 0.002, 0.003, 0.005, 0.0075, 0.01, 0.0125, 0.015, 0.0175, 0.02, 0.025, 0.03, 0.04, 0.05, 0.075, 0.10])
GAP, JUMP, SESSION = 1, 2, 3


@dataclass
class Result:
    entries: np.ndarray       # step index of each entry
    shortfall: np.ndarray     # (entries, distances): shortfall as a share of entry notional, 0 when not triggered
    cause: np.ndarray         # (entries, distances): 0 not triggered, else GAP, JUMP or SESSION
    days: np.ndarray          # (entries, distances): days the stop was held, to its trigger or the hold's end


def sigma_steps(track: Track) -> np.ndarray:
    """Each open step's Parkinson sigma (log), floored at the market's median so a flat step has none zero."""
    rng = np.where(track.is_open, track.high - track.low, np.nan)
    sigma = rng / np.sqrt(4 * np.log(2))
    median = np.nanmedian(np.where(sigma > 0, sigma, np.nan))
    return np.where(np.isfinite(sigma), np.maximum(sigma, median), np.nan)


def overshoot(track: Track) -> np.ndarray:
    """The expected log overshoot of a crossing in each step at the quote interval."""
    per_second = sigma_steps(track) / np.sqrt(track.session_hours * 3600.0)
    return SIEGMUND * RHO_1S * per_second * np.sqrt(QUOTE_GAP_S)


def jump_steps(track: Track) -> np.ndarray:
    """Open steps whose range is `JUMP_RANGES` times the market's median open step's (a bar's range is
    against its own open, so a gap is not in it)."""
    rng = np.where(track.is_open, track.high - track.low, np.nan)
    median = np.nanmedian(np.where(rng > 0, rng, np.nan))
    return np.where(np.isfinite(rng), rng >= JUMP_RANGES * median, False)


def entries_for(track: Track, mode: str) -> tuple[np.ndarray, np.ndarray]:
    """(entry steps, the last step each is watched to), by mode."""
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
    """Triggers and shortfalls of a stop on `side` ('long' or 'short') opened at each entry's close. With
    `gap_only_last` a stop watched to a reopening triggers there only on the gap, as a stop timed to a closure does."""
    sign = -1.0 if side == "long" else 1.0
    d = np.asarray(distances)
    level = np.log1p(-d) if side == "long" else np.log1p(d)       # log level relative to the entry's close
    notional_level = (1 - d) if side == "long" else (1 + d)       # level as a share of the entry price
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

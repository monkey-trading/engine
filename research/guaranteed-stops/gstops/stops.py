"""Trigger rates and expected shortfalls of guaranteed stops, per market, entry mode and distance.

`simulate` (gstops.sim) gives each entry's trigger and shortfall. This module sums them by week,
so a bootstrap over weeks keeps the clustering of gaps within a week and the overlap between
entries, and reads the statistics the premium needs:

    hazard           triggers per day a stop is held
    es_given_trig    expected shortfall past the level given a trigger (the premium per trigger that
                     makes expected premium income equal to expected gap cost)
    boot90           the 90th percentile of es_given_trig over 400 resamples of the weeks
"""

from dataclasses import dataclass

import numpy as np

from gstops import sim
from gstops.tracks import Track

SEED = 636
RESAMPLES = 400
MIN_TRIGGERS = 8


@dataclass
class Agg:
    """Per-week sums for one (track, mode, side): shape (weeks, distances) unless noted."""

    weeks: np.ndarray              # calendar week ids, (weeks,)
    n_entries: np.ndarray          # (weeks,)
    triggers: np.ndarray
    shortfall: np.ndarray
    days: np.ndarray
    gap_triggers: np.ndarray       # triggers that were a gap or a jump
    shortfall_max: np.ndarray      # (distances,)

    def totals(self):
        return self.triggers.sum(0), self.shortfall.sum(0), self.days.sum(0)


def aggregate(track: Track, mode: str, side: str, mask_fn=None, distances=None, scale: float = 1.0) -> Agg | None:
    """Per-week sums; `distances` replaces the grid, and `scale` divides each shortfall (to pool markets in their own units)."""
    entries, limit = sim.entries_for(track, mode)
    if mask_fn is not None:
        keep = mask_fn(track, entries)
        entries, limit = entries[keep], limit[keep]
    if len(entries) == 0:
        return None
    r = sim.simulate(track, entries, limit, side, sim.DISTANCES if distances is None else distances, gap_only_last=mode != "all")
    week = np.floor((track.t[entries] + track.week_offset) / 7).astype(int)
    weeks, inverse = np.unique(week, return_inverse=True)
    trig = r.cause > 0

    def by_week(a):
        out = np.zeros((len(weeks),) + a.shape[1:])
        np.add.at(out, inverse, a)
        return out

    n = np.bincount(inverse, minlength=len(weeks)).astype(float)
    return Agg(weeks, n, by_week(trig.astype(float)), by_week(r.shortfall * trig / scale), by_week(r.days),
               by_week(((r.cause == sim.GAP) | (r.cause == sim.JUMP)).astype(float)), (r.shortfall * trig).max(0) / scale)


def pool(aggs: list[Agg]) -> Agg:
    """The sum of several markets' aggregates over calendar weeks, which a shared grid aligns."""
    weeks = np.array(sorted({int(w) for a in aggs for w in a.weeks}))
    pos = {int(w): i for i, w in enumerate(weeks)}
    n_d = aggs[0].shortfall.shape[1]
    out = Agg(weeks, np.zeros(len(weeks)), np.zeros((len(weeks), n_d)), np.zeros((len(weeks), n_d)), np.zeros((len(weeks), n_d)),
              np.zeros((len(weeks), n_d)), np.max([a.shortfall_max for a in aggs], axis=0))
    for a in aggs:
        idx = [pos[int(w)] for w in a.weeks]
        out.n_entries[idx] += a.n_entries
        for field in ("triggers", "shortfall", "days", "gap_triggers"):
            getattr(out, field)[idx] += getattr(a, field)
    return out


def es_given_trig(shortfall: np.ndarray, triggers: np.ndarray) -> np.ndarray:
    with np.errstate(invalid="ignore", divide="ignore"):
        return np.where(triggers > 0, shortfall / triggers, np.nan)


def bootstrap(agg: Agg, rng: np.random.Generator) -> np.ndarray:
    """(RESAMPLES, distances) of es_given_trig over resamples of the weeks."""
    w = len(agg.n_entries)
    out = np.empty((RESAMPLES, agg.shortfall.shape[1]))
    for b in range(RESAMPLES):
        pick = rng.integers(0, w, w)
        out[b] = es_given_trig(agg.shortfall[pick].sum(0), agg.triggers[pick].sum(0))
    return out


def rows(symbol: str, source: str, mode: str, side: str, agg: Agg, grid=None) -> list[dict]:
    trig, short, days = agg.totals()
    est = es_given_trig(short, trig)
    boot = bootstrap(agg, np.random.default_rng(SEED))
    n = agg.n_entries.sum()
    out = []
    with np.errstate(invalid="ignore", divide="ignore"):
        for i, d in enumerate(sim.DISTANCES if grid is None else grid):
            col = boot[:, i][np.isfinite(boot[:, i])]
            ok = trig[i] >= MIN_TRIGGERS and len(col) > RESAMPLES * 0.9
            out.append({"symbol": symbol, "source": source, "mode": mode, "side": side, "distance": float(d), "entries": int(n),
                        "triggers": int(trig[i]), "trigger_share": float(trig[i] / n), "hazard_per_day": float(trig[i] / days[i]) if days[i] else np.nan,
                        "gap_share_of_triggers": float(agg.gap_triggers[:, i].sum() / trig[i]) if trig[i] else np.nan,
                        "es_given_trig_bps": float(est[i] * 1e4) if trig[i] else np.nan,
                        "boot90_bps": float(np.quantile(col, 0.9) * 1e4) if ok else np.nan,
                        "max_shortfall_bps": float(agg.shortfall_max[i] * 1e4), "estimable": bool(ok)})
    return out

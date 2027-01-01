"""Computes the trigger rates and expected shortfalls of guaranteed stops, for each market, entry mode and distance.

`gstops.sim.simulate` gives the trigger and the shortfall of each entry. This module sums them by week. A
bootstrap over weeks then keeps two properties of the data. Gaps cluster within a week, and entries overlap.

The module computes the statistics that the premium needs:

    hazard           triggers per day that a stop is held
    es_given_trig    expected shortfall past the level, given a trigger. This is the premium per trigger
                     that makes the expected premium income equal to the expected gap cost.
    boot90           the 90th percentile of es_given_trig over 400 resamples of the weeks

The module does not simulate stops or choose a premium. `sim.py` simulates stops, and `premium.py` chooses the
premium.
"""

from dataclasses import dataclass

import numpy as np

from gstops import sim
from gstops.tracks import Track

SEED = 636        # The seed of the bootstrap's random number generator, which makes the results repeatable.
RESAMPLES = 400  # The number of resamples of the weeks in the bootstrap.
MIN_TRIGGERS = 8  # The fewest triggers that a distance needs to be estimable.


@dataclass
class Agg:
    """The sums by week of one track, mode and side.

    Each array has the shape (weeks, distances), unless its comment says otherwise.
    """

    weeks: np.ndarray              # The calendar week ids, with shape (weeks,).
    n_entries: np.ndarray          # The number of entries in each week, with shape (weeks,).
    triggers: np.ndarray           # The number of triggers.
    shortfall: np.ndarray          # The sum of the shortfalls.
    days: np.ndarray               # The sum of the days that the stops were held.
    gap_triggers: np.ndarray       # The number of triggers that were a gap or a jump.
    shortfall_max: np.ndarray      # The largest shortfall over all weeks, with shape (distances,).

    def totals(self):
        """Returns the triggers, the shortfalls and the days, each summed over the weeks."""
        return self.triggers.sum(0), self.shortfall.sum(0), self.days.sum(0)


def aggregate(track: Track, mode: str, side: str, mask_fn=None, distances=None, scale: float = 1.0) -> Agg | None:
    """Returns the sums by week for the entries of `mode` on `side`, or `None` when there are no entries.

    The argument `distances` replaces the grid `sim.DISTANCES`. The argument `scale` divides each shortfall, so
    that the markets of one group can be pooled in their own units. The function `mask_fn(track, entries)`, when
    given, returns a flag for each entry, and only the entries with a true flag are selected. A stop whose `mode` is
    not `all` triggers at its last step only through a gap.
    """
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
    """Returns the sum of several markets' aggregates over calendar weeks.

    The week ids of the markets align only when the tracks start on the same date, as the tracks of one
    pooled group do. The largest shortfall is the largest over the markets.
    """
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
    """Returns the shortfall divided by the triggers, and NaN where there are no triggers."""
    with np.errstate(invalid="ignore", divide="ignore"):
        return np.where(triggers > 0, shortfall / triggers, np.nan)


def bootstrap(agg: Agg, rng: np.random.Generator) -> np.ndarray:
    """Returns an array of shape (`RESAMPLES`, distances) of `es_given_trig` over resamples of the weeks.

    Each resample draws as many weeks as there are, with replacement.
    """
    w = len(agg.n_entries)
    out = np.empty((RESAMPLES, agg.shortfall.shape[1]))
    for b in range(RESAMPLES):
        pick = rng.integers(0, w, w)
        out[b] = es_given_trig(agg.shortfall[pick].sum(0), agg.triggers[pick].sum(0))
    return out


def rows(symbol: str, source: str, mode: str, side: str, agg: Agg, grid=None) -> list[dict]:
    """Returns one row of statistics for each distance of `grid`, which defaults to `sim.DISTANCES`.

    A distance is estimable when it has at least `MIN_TRIGGERS` triggers and more than 90% of the resamples have
    a value. The value `boot90_bps` is NaN where the distance is not estimable. The columns that end in `_bps` are
    in basis points. The column `hazard_per_day` is in triggers per day. The columns `trigger_share` and
    `gap_share_of_triggers` are fractions.
    """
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

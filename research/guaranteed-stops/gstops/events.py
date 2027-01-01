"""Measures how far a share's proposed row depends on its few largest gaps in the hourly window.

`earnings_window` compares each share's earnings gaps inside the window with its earnings gaps over the whole
daily history.

`gap_sensitivity` prices one market again with its largest closure gaps in the window removed. Every other
market's results stay as committed. The comparison shows which events in the window set the market's minimum
distance.

Only the market's own hourly path changes. The pooled gap-timed curves come from the daily history, so they
keep the events.

This module does not write the result files. `stages.stage_events` does.
"""

import copy

import numpy as np

from gstops import io, premium, stages, stops, tracks
from gstops.gaps import WINDOW
from gstops.inputs import share_tracks
from gstops.tracks import Track, day_of

LARGEST = 3  # The number of largest closure gaps that `largest_gaps` returns.


def closure_gaps(track: Track) -> dict[int, float]:
    """Returns each closure's log gap, keyed by the closure's reopening step.

    A futures market's daily break is not a closure here, so it is left out.
    """
    return {int(k): float(track.open[k] - track.close[track.reopen[k]]) for k in np.flatnonzero(track.reopen >= 0) if track.kind[k] != "break"}


def earnings_window(share_days: list[Track]) -> list[dict]:
    """Returns one row for each share that has an earnings release both in the daily history and inside the window.

    A row holds the number of releases, and their mean absolute gap in bps, over the daily history and inside
    the window. It also holds the ratio of the window's mean to the history's mean. The first session of the
    grid has no session before it, so it has no gap and is not counted.
    """
    rows = []
    for t in share_days:
        gaps = [(day_of(t.stamp[k]), abs(t.open[k] - t.close[t.reopen[k]]) * 1e4) for k in np.flatnonzero(t.earnings & (t.reopen >= 0))]
        inside = [g for d, g in gaps if WINDOW[0] <= d <= WINDOW[1]]
        if gaps and inside:
            history, window = float(np.mean([g for _, g in gaps])), float(np.mean(inside))
            rows.append({"symbol": t.symbol, "releases": len(gaps), "mean_abs_gap_bps": history, "window_releases": len(inside),
                         "window_mean_abs_gap_bps": window, "window_over_history": window / history})
    return rows


def largest_gaps(track: Track, daily: Track | None = None) -> list[dict]:
    """Returns the `LARGEST` closure gaps in the window by absolute size, from the hourly `track`.

    Each row has `step`, `date`, `hourly_gap_bps` and `daily_gap_bps`.
    The last one is the gap of the same session in the daily track `daily`, which is NaN when `daily` is
    `None` or has no gap on that date.
    """
    in_window = {k: g for k, g in closure_gaps(track).items() if WINDOW[0] <= day_of(track.stamp[k]) <= WINDOW[1]}
    daily_gap = {}
    if daily is not None:
        daily_gap = {day_of(daily.stamp[k]): float(daily.open[k] - daily.close[daily.reopen[k]]) for k in np.flatnonzero(daily.reopen >= 0)}
    out = []
    for k in sorted(in_window, key=lambda k: -abs(in_window[k]))[:LARGEST]:
        day = day_of(track.stamp[k])
        out.append({"step": k, "date": str(day), "hourly_gap_bps": in_window[k] * 1e4, "daily_gap_bps": daily_gap.get(day, float("nan")) * 1e4})
    return out


def market_tracks(symbol: str) -> tuple[Track, Track]:
    """Returns the hourly track and the daily track of a share, in that order.

    The function raises `StopIteration` for a symbol that is not one of the study's shares.
    """
    return next(t for t in tracks.hourly_tracks() if t.symbol == symbol), next(t for t in share_tracks() if t.symbol == symbol)


def repriced(symbol: str, track: Track, deltas: dict[int, float], index_rows: list[dict], tail: list[dict], sigma: dict) -> dict:
    """Returns the market's proposed row after `deltas` are added to the gaps at the given reopening steps.

    The function prices `symbol` again from its changed hourly track. It reuses every other row of
    `index_rows`, including the pooled rows.
    """
    t = copy.deepcopy(track)
    tracks.shift_gaps(t, deltas)
    new = [r for side in ("long", "short") for r in stops.rows(symbol, "hourly", "all", side, stops.aggregate(t, "all", side))]
    kept = [r for r in index_rows if not (r["symbol"] == symbol and r["source"] == "hourly")]
    built = stages.build_premium(premium.index_rows(kept + new), tail, sigma)
    return next(r for r in built["summary"] if r["symbol"] == symbol)


def gap_sensitivity(symbol: str, hourly: Track, events: list[dict]) -> list[dict]:
    """Returns the market's row priced again from the committed results, then its row without each of `events`, then without all of them."""
    index_rows, tail = io.read_rows("stops.csv"), io.read_rows("tail_ratio.csv")
    sigma = {r["symbol"]: r["sigma_gap_bps"] / 1e4 for r in io.read_rows("gap_sigma.csv")}
    gaps = closure_gaps(hourly)
    scenarios = [("committed", {})]
    scenarios += [(f"without {e['date']}", {e["step"]: -gaps[e["step"]]}) for e in events]
    scenarios.append((f"without the {LARGEST} largest", {e["step"]: -gaps[e["step"]] for e in events}))
    rows = []
    for label, deltas in scenarios:
        r = repriced(symbol, hourly, deltas, index_rows, tail, sigma)
        rows.append({"symbol": symbol, "scenario": label, "gaps_changed": len(deltas), "min_distance_bps": r["min_distance_bps"],
                     "premium_bps": r["premium_bps"], "max_distance_bps": r["max_distance_bps"]})
    return rows

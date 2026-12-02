"""The house's worst-case gap shortfall from a guaranteed-stop book, per market and in total, and the caps that hold it.

Shortfall is what the house pays past each stop's level, per unit of the stop's entry notional.
A book of stops is worst when every stop sits at its market's minimum distance and every one is on
the side a gap hurts, so a market's worst-case shortfall is its notional times the larger side's
`h = max(0, gap - d_min)`, with the gap the largest closure gap on record scaled by the market's
long-history tail ratio. Across markets the weeks are the same calendar weeks, so gaps that cluster
add.

The caps follow the stress levels. Level 1 starts when a market's exposure is `u1` (80%) of its
cap, so the house already accepts, from ordinary positions at `u1` of a market's cap, the loss a
gap `G` of that market costs, `u1 x cap x G`. A guaranteed-stop book may use a stated share `w` of
that acceptance: its notional cap is `w x u1 x cap x G / h`, never above the market's own cap.
The total cap is the same sum over the launch mix's worst joint week, so level 1 is never reached by
the guaranteed stops alone.
"""

from datetime import date

import numpy as np

from gstops.tracks import Track, day_of

SHARE_OF_LEVEL_ONE = 0.25   # w: the share of level 1's acceptance guaranteed stops may use
BOOK_SHARE = 0.25           # the share of positions carrying a guaranteed stop, for the launch book


def side_shortfall(gap_log: np.ndarray, distance: float, side: str) -> np.ndarray:
    """Shortfall per unit of entry notional of a stop at `distance` after a log gap, for each gap."""
    px = np.exp(gap_log)
    return np.maximum(((1 - distance) - px) if side == "long" else (px - (1 + distance)), 0.0)


def closures(track: Track, minimum_hours: float = 3.0) -> tuple[np.ndarray, np.ndarray, list[date]]:
    """(reopening steps, their log gaps, their dates) for closures of `minimum_hours` or more; roll-flagged
    gaps have been replaced already."""
    ks = [k for k in np.flatnonzero(track.reopen >= 0) if track.kind[k] != "break"]
    return np.array(ks), np.array([track.open[k] - track.close[track.reopen[k]] for k in ks]), [day_of(track.stamp[k]) for k in ks]


def week_of(day: date) -> tuple[int, int]:
    iso = day.isocalendar()
    return iso[0], iso[1]


def worst_gap(track: Track, kappa: float) -> dict:
    """The largest closure gap each way, as simple returns, scaled in log by the tail ratio. A market with no
    closures (crypto) takes its largest hour excursion from the open."""
    _, g, _ = closures(track)
    if len(g) == 0:
        up = float(np.nanmax(track.high - track.open))
        down = float(np.nanmax(track.open - track.low))
    else:
        up, down = float(g.max()), float(-g.min())
    return {"down": float(1 - np.exp(-kappa * max(down, 0.0))), "up": float(np.exp(kappa * max(up, 0.0)) - 1)}


def minimum_gap_cost(gap: dict, d_min: float) -> dict:
    return {"long": max(gap["down"] - d_min, 0.0), "short": max(gap["up"] - d_min, 0.0)}


def weekly_shortfall(track: Track, d_min: float, side: str, kappa: float = 1.0) -> dict[tuple[int, int], float]:
    """Per calendar week, the largest shortfall of a stop at `d_min` among the week's closures (log gaps scaled by `kappa`);
    for a market with no closures, among its steps' excursions."""
    _, g, days = closures(track)
    if len(g) == 0:  # no closures: each open step's excursion from its open stands in for a gap
        steps = np.flatnonzero(track.is_open)
        g = (track.low - track.open)[steps] if side == "long" else (track.high - track.open)[steps]
        days = [day_of(track.stamp[k]) for k in steps]
    out: dict = {}
    for gap, day in zip(g, days, strict=True):
        w = week_of(day)
        out[w] = max(out.get(w, 0.0), float(side_shortfall(np.array([kappa * gap]), d_min, side)[0]))
    return out


def weekly_from_spans(spans: list[tuple[date, str, float]], d_min: float, side: str) -> dict[tuple[int, int], float]:
    """The same from a daily series' closure-spanning returns, which overstate a gap by the session after it."""
    out: dict = {}
    for day, _, r in spans:
        w = week_of(day)
        out[w] = max(out.get(w, 0.0), float(side_shortfall(np.array([r]), d_min, side)[0]))
    return out

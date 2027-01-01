"""Computes the house's worst-case gap shortfall from a book of guaranteed stops, and the caps that limit it.

The shortfall of a stop is the amount that the house pays beyond the stop's level. It is measured per unit of
the stop's entry notional.

A book of stops loses the most when every stop sits at its market's minimum distance `d_min`, and every stop is
on the side that a gap hurts. A market's worst-case shortfall is then its notional times `h`, where
`h = max(0, gap - d_min)` for the larger side. The gap is the market's largest closure gap in its track, scaled
in log terms by the market's long-history tail ratio.

Across markets, the weeks are the same calendar weeks. Gaps that cluster in one week therefore add up.

The caps follow the stress levels. Stress level 1 starts when a market's exposure reaches the share `u1` of its
cap. The launch genesis sets `u1` to 80%. The house therefore already accepts a loss from ordinary positions at `u1` of a market's cap. A gap `G` of
that market costs `u1 x cap x G`. A book of guaranteed stops may use a stated share `w` of that accepted loss.
Its notional cap is `w x u1 x cap x G / h`, and never more than the market's own cap.

The total cap is the same calculation over the worst joint week of the launch market mix. The total cap therefore keeps the
guaranteed stops alone from reaching stress level 1.
"""

from datetime import date

import numpy as np

from gstops.tracks import Track, day_of

SHARE_OF_LEVEL_ONE = 0.25   # `w` in the module documentation: the share of stress level 1's accepted loss that guaranteed stops may use.
BOOK_SHARE = 0.25           # The share of positions that carry a guaranteed stop in the launch book. It is the middle of the three shares that `stages.stage_caps` simulates.


def side_shortfall(gap_log: np.ndarray, distance: float, side: str) -> np.ndarray:
    """Returns the shortfall per unit of entry notional of a stop at `distance` after each log gap in `gap_log`.

    `side` is `"long"` or `"short"`. The shortfall is never negative.
    """
    px = np.exp(gap_log)
    return np.maximum(((1 - distance) - px) if side == "long" else (px - (1 + distance)), 0.0)


def closures(track: Track, minimum_hours: float = 3.0) -> tuple[np.ndarray, np.ndarray, list[date]]:
    """Returns the reopening steps, their log gaps and their dates, for every closure that is not a daily break.

    A daily break is a closure shorter than `tracks.BREAK_HOURS`, which is 3 hours. The argument `minimum_hours`
    is not read. For a futures market, `tracks.hourly_tracks` has replaced the roll-flagged gaps before this function runs.
    """
    ks = [k for k in np.flatnonzero(track.reopen >= 0) if track.kind[k] != "break"]
    return np.array(ks), np.array([track.open[k] - track.close[track.reopen[k]] for k in ks]), [day_of(track.stamp[k]) for k in ks]


def week_of(day: date) -> tuple[int, int]:
    """Returns the ISO year and ISO week number of `day`."""
    iso = day.isocalendar()
    return iso[0], iso[1]


def worst_gap(track: Track, kappa: float) -> dict:
    """Returns the market's largest closure gap in each direction, as simple returns under the keys `down` and `up`.

    Each gap is scaled in log terms by the tail ratio `kappa` before it becomes a simple return. A market with no
    closures, such as a crypto market, uses its largest excursion within one hour step instead. That excursion is
    measured from the step's open to its high or low.
    """
    _, g, _ = closures(track)
    if len(g) == 0:
        up = float(np.nanmax(track.high - track.open))
        down = float(np.nanmax(track.open - track.low))
    else:
        up, down = float(g.max()), float(-g.min())
    return {"down": float(1 - np.exp(-kappa * max(down, 0.0))), "up": float(np.exp(kappa * max(up, 0.0)) - 1)}


def minimum_gap_cost(gap: dict, d_min: float) -> dict:
    """Returns `h = max(0, gap - d_min)` for each side, from the `down` and `up` gaps that `worst_gap` gives."""
    return {"long": max(gap["down"] - d_min, 0.0), "short": max(gap["up"] - d_min, 0.0)}


def weekly_shortfall(track: Track, d_min: float, side: str, kappa: float = 1.0) -> dict[tuple[int, int], float]:
    """Returns, for each calendar week, the largest shortfall of a stop at `d_min` among the week's closures.

    The log gaps are scaled by `kappa` first. A market with no closures uses the excursion of each open step
    from its open instead. The excursion is the step's low for a long stop and its high for a short stop. Each key is an ISO
    year and week number.
    """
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
    """Returns the same weekly shortfalls as `weekly_shortfall`, from a daily series' closure-spanning returns.

    Such a return also includes the session after the closure, so it overstates the gap. The returns are not
    scaled.
    """
    out: dict = {}
    for day, _, r in spans:
        w = week_of(day)
        out[w] = max(out.get(w, 0.0), float(side_shortfall(np.array([r]), d_min, side)[0]))
    return out

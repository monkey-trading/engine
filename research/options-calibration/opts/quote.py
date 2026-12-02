"""The quoted level of a binary: the volatility index times a ratio, and the hours the bet has left."""

import numpy as np

from opts import io

EXPIRY_HOUR = 8  # a daily or weekly bet ends in the hour from 07:00 to 08:00 UTC


def profile_rms(profile):
    """The root mean square of the hour factors over the day: 1 for the factors the proposal states."""
    return float(np.sqrt(np.mean(np.square(profile))))


def cumulative_squares(profile, hod):
    """Running sum of the squared hour factor over the hours of a history: entry j is the sum before the hour that starts at j."""
    return np.concatenate([[0.0], np.cumsum(np.square(np.asarray(profile, float)[hod]))])


def remaining_factor(cum, start, end):
    """Root mean square of the hour factor over the time from `start` to `end`, both hour boundaries of the history `cum` was
    built on (`start` may fall inside an hour, `end` is a whole one after it). Equal to the factor of the one hour when the time
    left is inside it, and to the day's root mean square (1) over a whole day."""
    start = np.asarray(start, float)
    b = np.floor(start).astype(int)
    part = (b + 1 - start) * (cum[b + 1] - cum[b])
    whole = cum[np.asarray(end, int)] - cum[b + 1]
    return np.sqrt((part + whole) / (np.asarray(end, float) - start))


def all_ratios(short):
    """Every ratio of the quoted level to the volatility index: each kind's, times the largest factor it can meet."""
    top = max(short["hour_profile"])
    return [short["ratios"][k] * top for k in ("hourly", "daily", "weekly")]


def quoted_levels(cur, short):
    """The quoted level at every hour of the index's history, for each kind at its listing: DVOL times its ratio, and for an
    hourly bet the factor of its hour. A daily or weekly bet ends in the hour from 07:00 to 08:00, whose factor is the level it
    ends at (`final`)."""
    ts, _, close = io.dvol(cur, 3600)
    hod = ((ts // 3_600_000) % 24).astype(int)
    prof = np.array(short["hour_profile"])
    return {"hourly": close * short["ratios"]["hourly"] * prof[hod], "daily": close * short["ratios"]["daily"],
            "weekly": close * short["ratios"]["weekly"]}


def final_levels(cur, short):
    """The level a daily or weekly bet ends at, in its last hour: its listing level times that hour's factor."""
    lv = quoted_levels(cur, short)
    f = short["hour_profile"][EXPIRY_HOUR - 1]
    return {"hourly": lv["hourly"], "daily": lv["daily"] * f, "weekly": lv["weekly"] * f}


def bound_levels(cur, short):
    """Every quoted level a bound must hold: the hourly level of each hour, and a daily or weekly level at the lowest and highest
    factor of the hours it can have left."""
    lv = quoted_levels(cur, short)
    lo, hi = min(short["hour_profile"]), max(short["hour_profile"])
    return [lv["hourly"], lv["daily"] * lo, lv["daily"] * hi, lv["weekly"] * lo, lv["weekly"] * hi]

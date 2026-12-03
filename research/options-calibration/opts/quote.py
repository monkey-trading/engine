"""The quoted level of a binary: the volatility index times the ratio of the life a bet has left and the factor of the hours it has left."""

import numpy as np

from opts import io

EXPIRY_HOUR = 8  # a daily or weekly bet ends in the hour from 07:00 to 08:00 UTC
LIFE_KNOTS_H = (1.0, 24.0, 168.0)  # the lives the hourly, daily and weekly ratios belong to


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


def ratio_at(ratios, hours_left):
    """The ratio of the quoted level to the volatility index for a bet with `hours_left` of life: the hourly ratio at one hour, the
    daily at a day and the weekly at a week, joined by straight lines in the log of the life so that a quote moves smoothly as the
    life runs out, and held at the ends."""
    return np.interp(np.log(np.asarray(hours_left, float)), np.log(LIFE_KNOTS_H), [ratios["hourly"], ratios["daily"], ratios["weekly"]])


def all_ratios(short):
    """The largest multiple of the volatility index a bet of each kind is quoted at: an hourly bet at the busiest hour's factor, a
    daily or weekly one at the day's root mean square of 1, which no stretch of the hours left to 08:00 exceeds for a life of whole days."""
    r = short["ratios"]
    return [r["hourly"] * max(short["hour_profile"]), r["daily"], r["weekly"]]


def levels_at(cur, short, kind, hours_left):
    """The quoted level, at every hour of the index's history, of a bet of `kind` with at most an hour of life left: the index times
    the ratio of that life and the factor of the hour it ends in, which for an hourly bet is the hour it is struck in and for a
    daily or weekly bet is the hour from 07:00 to 08:00. A longer life takes the root mean square of the factors of its hours
    (`remaining_factor`), which this does not."""
    ts, _, close = io.dvol(cur, 3600)
    prof = np.array(short["hour_profile"])
    f = prof[((ts // 3_600_000) % 24).astype(int)] if kind == "hourly" else prof[EXPIRY_HOUR - 1]
    return close * float(ratio_at(short["ratios"], hours_left)) * f


def bound_levels(cur, short):
    """Every quoted level a bound must hold: the index times each multiple a bet can be quoted at, at the lowest and the highest of
    them. An hourly bet takes its hour's factor; a daily or weekly bet the factor of its last hour (07:00 to 08:00) at the least and
    the day's root mean square of 1 at the most."""
    _, _, close = io.dvol(cur, 3600)
    prof, r = short["hour_profile"], short["ratios"]
    pairs = [(r["hourly"], min(prof)), (r["hourly"], max(prof)), (r["daily"], prof[EXPIRY_HOUR - 1]), (r["daily"], 1.0),
             (r["weekly"], prof[EXPIRY_HOUR - 1]), (r["weekly"], 1.0)]
    return [close * ratio * f for ratio, f in pairs]

"""This module computes the quoted level of a binary bet, which is the volatility index times two factors.

One factor is the ratio that belongs to the life the bet has left. The other is the factor of the hours that it has
left. The ratios and factors come from the short-dated study, `opts.stage_short`.

This module does not price a bet. Its callers, such as `opts.binhouse`, pass the quoted level to `opts.binary.price`.
"""

import numpy as np

from opts import io

# A daily or weekly bet ends in the hour from 07:00 to 08:00 UTC, so the hour factor at index 7 applies to its last
# hour.
EXPIRY_HOUR = 8
# The lives, in hours, that the hourly, daily and weekly ratios belong to.
LIFE_KNOTS_H = (1.0, 24.0, 168.0)


def profile_rms(profile):
    """Returns the root mean square of the hour factors over the day. It is 1 for the factors that the proposal
    states."""
    return float(np.sqrt(np.mean(np.square(profile))))


def cumulative_squares(profile, hod):
    """Returns the running sum of the squared hour factor over the hours of a history.

    The argument `hod` is the hour of the day of each hour of the history. Entry `j` of the result is the sum over
    the hours before the hour that starts at `j`, so the result has one entry more than `hod`.
    """
    return np.concatenate([[0.0], np.cumsum(np.square(np.asarray(profile, float)[hod]))])


def remaining_factor(cum, start, end):
    """Returns the root mean square of the hour factor over the time from `start` to `end`, in hours.

    The argument `cum` is what `cumulative_squares` returns for the history. The time `start` is in hours of that
    history and may fall inside an hour. The time `end` is a whole hour of the history, later than `start`. When the
    time left is inside one hour, the result is that hour's factor. Over whole days, it is the day's root mean
    square, which is 1.
    """
    start = np.asarray(start, float)
    b = np.floor(start).astype(int)
    part = (b + 1 - start) * (cum[b + 1] - cum[b])
    whole = cum[np.asarray(end, int)] - cum[b + 1]
    return np.sqrt((part + whole) / (np.asarray(end, float) - start))


def ratio_at(ratios, hours_left):
    """Returns the ratio of the quoted level to the volatility index for a bet with `hours_left` of life.

    The ratio is the hourly ratio at one hour, the daily ratio at a day and the weekly ratio at a week. Between two
    of these lives, it follows a straight line in the logarithm of the life, so that a quote moves smoothly as the
    life runs out. Outside them, it takes the value at the nearest end.
    """
    return np.interp(np.log(np.asarray(hours_left, float)), np.log(LIFE_KNOTS_H), [ratios["hourly"], ratios["daily"], ratios["weekly"]])


def all_ratios(short):
    """Returns the multiple of the volatility index that the study uses as the largest for each kind of bet.

    The result is a list for the kinds hourly, daily and weekly. An hourly bet takes the factor of the busiest hour.
    A daily or weekly bet takes the day's root mean square, which is 1.
    """
    r = short["ratios"]
    return [r["hourly"] * max(short["hour_profile"]), r["daily"], r["weekly"]]


def levels_at(cur, short, kind, hours_left):
    """Returns the quoted level at every hour of the index's history, for a bet of `kind` with `hours_left` of life.

    The level is the index times the ratio for that life, times the factor of the hour in which the bet ends. An
    hourly bet ends in the hour that it is struck in. A daily or weekly bet ends in the hour from 07:00 to 08:00
    UTC. The function uses a single hour's factor, so it suits a bet with at most an hour of life left. A longer
    life takes the root mean square of the factors of its hours, which `remaining_factor` computes.
    """
    ts, _, close = io.dvol(cur, 3600)
    prof = np.array(short["hour_profile"])
    f = prof[((ts // 3_600_000) % 24).astype(int)] if kind == "hourly" else prof[EXPIRY_HOUR - 1]
    return close * float(ratio_at(short["ratios"], hours_left)) * f


def bound_levels(cur, short):
    """Returns the lowest and highest quoted levels that the limits must hold, at every hour of the index's history.

    Each is the index times a multiple at which a bet can be quoted. An hourly bet takes the lowest and highest
    factors of the hours of the day. A daily or weekly bet takes the factor of its last hour, from 07:00 to 08:00,
    at the least, and the day's root mean square of 1 at the most. The result is a list of six arrays, a lowest
    and a highest for each kind.
    """
    _, _, close = io.dvol(cur, 3600)
    prof, r = short["hour_profile"], short["ratios"]
    pairs = [(r["hourly"], min(prof)), (r["hourly"], max(prof)), (r["daily"], prof[EXPIRY_HOUR - 1]), (r["daily"], 1.0),
             (r["weekly"], prof[EXPIRY_HOUR - 1]), (r["weekly"], 1.0)]
    return [close * ratio * f for ratio, f in pairs]

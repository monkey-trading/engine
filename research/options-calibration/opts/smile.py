"""This module defines the house's smile, and fits it to a venue's option trades.

There is one smile for each expiry, with three parameters: `sigma(m) = atm + skew * m + curv * m^2`. The volatility
`sigma` is in vol points. The moneyness is `m = ln(K / F) / (atm / 100 * sqrt(T))`, with `T` in years. It is the
strike's distance from the forward in standard deviations of the expiry's own ATM volatility.

A standardised moneyness makes the skew and the curvature comparable across tenors. The engine can compute it from
the smile's own ATM level. The house prices with `m` clipped to plus or minus 3, so that the quadratic wing stops where
no trade has fitted it. The fit uses `|m|` up to 2.5.

This module does not read trades from disk or decide which trades belong to one expiry. `opts.fits` does that.
"""

import re
from datetime import datetime, timedelta, timezone

import numpy as np

YEAR_MS = 365.0 * 86_400_000
MONTHS = {m: i + 1 for i, m in enumerate("JAN FEB MAR APR MAY JUN JUL AUG SEP OCT NOV DEC".split())}
NAME = re.compile(r"^(BTC|ETH)-(\d{1,2})([A-Z]{3})(\d{2})-(\d+(?:d\d+)?)-([CP])$")
# Trades beyond this many standard deviations from the forward are not fitted.
FIT_RANGE = 2.5
# The fewest trades, the fewest strikes, and the fewest trades within half a standard deviation of the forward, that a
# fit needs.
MIN_TRADES, MIN_STRIKES, MIN_NEAR = 12, 4, 3


def parse(name: str):
    """Returns `(expiry in ms, strike, is_call)` of an instrument name such as `BTC-15SEP20-9375-P`, or `None`.

    The function returns `None` for a name that does not match that form. The expiry is 08:00 UTC on the named day.
    """
    m = NAME.match(name)
    if not m:
        return None
    day, mon, yy, strike, cp = m.group(2), m.group(3), m.group(4), m.group(5), m.group(6)
    exp = datetime(2000 + int(yy), MONTHS[mon], int(day), 8, tzinfo=timezone.utc)
    return int(exp.timestamp() * 1000), float(strike.replace("d", ".")), cp == "C"


def is_last_friday(ms: int) -> bool:
    """Returns whether `ms`, a time in milliseconds, is on the last Friday of its month in UTC."""
    d = datetime.fromtimestamp(ms / 1000, tz=timezone.utc)
    return d.weekday() == 4 and (d + timedelta(days=7)).month != d.month


def tenor_class(expiry_ms: int, now_ms: int):
    """Returns the tenor class of an expiry, as seen from `now_ms`, or `None` for an expiry in neither class.

    The class is `"weekly"` for a Friday expiry from 2 up to but not including 9 days out. It is `"monthly"` for a
    last-Friday expiry from 20 up to but not including 45 days out.
    """
    days = (expiry_ms - now_ms) / 86_400_000
    d = datetime.fromtimestamp(expiry_ms / 1000, tz=timezone.utc)
    if d.weekday() == 4 and 2 <= days < 9:
        return "weekly"
    if is_last_friday(expiry_ms) and 20 <= days < 45:
        return "monthly"
    return None


def moneyness(strike, fwd, atm_pts, t_years):
    """Returns the moneyness `ln(strike / fwd) / (atm_pts / 100 * sqrt(t_years))`, for an ATM level in vol points."""
    return np.log(strike / fwd) / (atm_pts / 100.0 * np.sqrt(t_years))


def smile(m, atm, skew, curv):
    """Returns the smile's volatility in vol points at the moneyness `m`."""
    return atm + skew * m + curv * m * m


def fit(strike, fwd, iv, t_years, weight=None, iterations=3):
    """Fits the three parameters to the trades' IVs, in vol points, by iteratively reweighted least squares.

    The function returns `(atm, skew, curv, rmse, n_used)`. It returns `None` when the trades cannot fix the smile.
    That is the case in four situations:

    - there are fewer than `MIN_TRADES` trades;
    - there are fewer than `MIN_STRIKES` strikes;
    - there are fewer than `MIN_NEAR` trades within half a standard deviation of the forward;
    - the fitted ATM level is 1 vol point or less.

    The counts are of the trades with a positive IV, inside `FIT_RANGE` of the forward.

    The moneyness scale uses the fitted ATM level. The function makes three passes, starting from the median IV of the
    nearest trades. The skew and the curvature that it returns are those of the last pass, which was fitted at the
    scale of the pass before it.
    """
    strike, fwd, iv, t_years = (np.asarray(a, float) for a in (strike, fwd, iv, t_years))
    w = np.ones_like(iv) if weight is None else np.asarray(weight, float)
    ok = np.isfinite(iv) & (iv > 0)
    if ok.sum() < MIN_TRADES:
        return None
    strike, fwd, iv, t_years, w = strike[ok], fwd[ok], iv[ok], t_years[ok], w[ok]
    raw = np.abs(np.log(strike / fwd))
    atm = float(np.median(iv[np.argsort(raw)[: max(3, len(iv) // 5)]]))
    for _ in range(iterations):
        m = moneyness(strike, fwd, atm, t_years)
        keep = np.abs(m) <= FIT_RANGE
        if keep.sum() < MIN_TRADES or len(np.unique(strike[keep])) < MIN_STRIKES or (np.abs(m[keep]) <= 0.5).sum() < MIN_NEAR:
            return None
        mk, yk, wk = m[keep], iv[keep], w[keep]
        a = np.stack([np.ones_like(mk), mk, mk * mk], axis=1)
        ww = wk.copy()
        for _ in range(4):  # Huber reweighting, with the scale taken from the median absolute residual.
            sw = np.sqrt(ww)
            beta = np.linalg.lstsq(a * sw[:, None], yk * sw, rcond=None)[0]
            r = yk - a @ beta
            s = max(1.4826 * np.median(np.abs(r)), 0.25)
            ww = wk * np.minimum(1.0, 1.345 * s / np.maximum(np.abs(r), 1e-12))
        atm = float(beta[0])
        if not atm > 1:
            return None
    rmse = float(np.sqrt(np.average(r * r, weights=wk)))
    return atm, float(beta[1]), float(beta[2]), rmse, int(keep.sum())

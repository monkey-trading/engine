"""The house's smile and its fit to a venue's option trades.

One smile per expiry, three parameters: sigma(m) = atm + skew * m + curv * m^2, in vol points, where
m = ln(K / F) / (atm / 100 * sqrt(T)) is the strike's distance from the forward in standard deviations of
the expiry's own ATM volatility, T in years. A standardised moneyness makes skew and curvature comparable
across tenors, and the engine can compute it from the smile's own ATM level. The house prices with m clipped
to +-3, so the quadratic wing stops where no trade has fitted it (the fit uses |m| up to 2.5).
"""

import re
from datetime import datetime, timedelta, timezone

import numpy as np

YEAR_MS = 365.0 * 86_400_000
MONTHS = {m: i + 1 for i, m in enumerate("JAN FEB MAR APR MAY JUN JUL AUG SEP OCT NOV DEC".split())}
NAME = re.compile(r"^(BTC|ETH)-(\d{1,2})([A-Z]{3})(\d{2})-(\d+(?:d\d+)?)-([CP])$")
FIT_RANGE = 2.5  # trades beyond this many standard deviations from the forward are not fitted
MIN_TRADES, MIN_STRIKES, MIN_NEAR = 12, 4, 3


def parse(name: str):
    """(expiry in ms, strike, is_call) of an instrument name such as BTC-15SEP20-9375-P, or None."""
    m = NAME.match(name)
    if not m:
        return None
    day, mon, yy, strike, cp = m.group(2), m.group(3), m.group(4), m.group(5), m.group(6)
    exp = datetime(2000 + int(yy), MONTHS[mon], int(day), 8, tzinfo=timezone.utc)
    return int(exp.timestamp() * 1000), float(strike.replace("d", ".")), cp == "C"


def is_last_friday(ms: int) -> bool:
    d = datetime.fromtimestamp(ms / 1000, tz=timezone.utc)
    return d.weekday() == 4 and (d + timedelta(days=7)).month != d.month


def tenor_class(expiry_ms: int, now_ms: int):
    """'weekly' for a Friday expiry 2 to 9 days out, 'monthly' for a last-Friday one 20 to 45 days out."""
    days = (expiry_ms - now_ms) / 86_400_000
    d = datetime.fromtimestamp(expiry_ms / 1000, tz=timezone.utc)
    if d.weekday() == 4 and 2 <= days < 9:
        return "weekly"
    if is_last_friday(expiry_ms) and 20 <= days < 45:
        return "monthly"
    return None


def moneyness(strike, fwd, atm_pts, t_years):
    return np.log(strike / fwd) / (atm_pts / 100.0 * np.sqrt(t_years))


def smile(m, atm, skew, curv):
    return atm + skew * m + curv * m * m


def fit(strike, fwd, iv, t_years, weight=None, iterations=3):
    """Fit the three parameters to trades' IVs (vol points) by iteratively reweighted least squares.

    Returns (atm, skew, curv, rmse, n_used) or None when the trades cannot pin the smile down: too few,
    too few strikes, or fewer than MIN_NEAR within half a standard deviation of the forward.
    The moneyness scale uses the fitted ATM level, iterated from the median IV of the nearest trades; the
    skew and curvature returned are those of the last pass, fitted at the scale of the pass before it.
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
        for _ in range(4):  # Huber reweighting, scale from the median absolute residual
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

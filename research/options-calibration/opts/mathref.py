"""Reference maths for the fixed-point implementation: exp, ln, the normal CDF and Black-Scholes.

The reference is mpmath at 60 digits (`mpmath.exp`, `mpmath.log`, `mpmath.erfc`), so every value is correct
to far more digits than the engine's nine decimals. Black-Scholes is written on a unit forward with no
discounting (Black-76 at rate zero), the form the house quotes in: call = N(d1) - K N(d2),
put = K N(-d2) - N(-d1), with d1 = (-ln K + s^2 / 2) / s and s = sigma sqrt(T).
"""

from decimal import ROUND_HALF_EVEN, Decimal, localcontext

import mpmath as mp

mp.mp.dps = 60
YEAR_MIN = 365 * 24 * 60


def exp(x):
    return mp.exp(mp.mpf(x))


def ln(x):
    return mp.log(mp.mpf(x))


def ncdf(d):
    """N(d) = erfc(-d / sqrt 2) / 2, accurate in both tails."""
    return mp.erfc(-mp.mpf(d) / mp.sqrt(2)) / 2


def d1d2(strike, sigma, t_years):
    s = mp.mpf(sigma) * mp.sqrt(mp.mpf(t_years))
    d1 = (-mp.log(mp.mpf(strike)) + s * s / 2) / s
    return d1, d1 - s


def call(strike, sigma, t_years):
    d1, d2 = d1d2(strike, sigma, t_years)
    return ncdf(d1) - mp.mpf(strike) * ncdf(d2)


def put(strike, sigma, t_years):
    d1, d2 = d1d2(strike, sigma, t_years)
    return mp.mpf(strike) * ncdf(-d2) - ncdf(-d1)


def dec(x, places=18) -> str:
    """The value as a plain decimal string (no exponent) rounded half-even to `places`."""
    q = Decimal(1).scaleb(-places)
    with localcontext() as ctx:
        ctx.prec = 120
        return format(Decimal(mp.nstr(x, 80, min_fixed=-100, max_fixed=100)).quantize(q, rounding=ROUND_HALF_EVEN), "f")


def raw9(x) -> int:
    """The value in the engine's units, round half even to 9 decimals."""
    with localcontext() as ctx:
        ctx.prec = 120
        return int(Decimal(mp.nstr(x, 80, min_fixed=-100, max_fixed=100)).scaleb(9).to_integral_value(rounding=ROUND_HALF_EVEN))

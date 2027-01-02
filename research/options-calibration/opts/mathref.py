"""This module computes reference values of exp, ln, the normal CDF and Black-Scholes prices, to check the engine's
fixed-point maths.

The reference is mpmath at 60 digits, with `mpmath.exp`, `mpmath.log` and `mpmath.erfc`. Every value is therefore
correct to far more digits than the nine decimals of the engine's `Fixed` values.

Black-Scholes is written on a unit forward with no discounting, which is Black-76 at a rate of zero. This is the
form that the house quotes in. Let `s = sigma * sqrt(T)` and `d1 = (-ln K + s^2 / 2) / s`. Then the call is
`N(d1) - K N(d2)`, and the put is `K N(-d2) - N(-d1)`.

This module does not choose the inputs or write the vectors. `opts.vectors` does that.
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
    """Returns `N(d) = erfc(-d / sqrt 2) / 2`, which is accurate in both tails."""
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
    """Returns `x` as a plain decimal string with no exponent, rounded half to even to `places` decimals."""
    q = Decimal(1).scaleb(-places)
    with localcontext() as ctx:
        ctx.prec = 120
        return format(Decimal(mp.nstr(x, 80, min_fixed=-100, max_fixed=100)).quantize(q, rounding=ROUND_HALF_EVEN), "f")


def raw9(x) -> int:
    """Returns `x` as an integer in the engine's raw units, which are nine decimals, rounded half to even."""
    with localcontext() as ctx:
        ctx.prec = 120
        return int(Decimal(mp.nstr(x, 80, min_fixed=-100, max_fixed=100)).scaleb(9).to_integral_value(rounding=ROUND_HALF_EVEN))

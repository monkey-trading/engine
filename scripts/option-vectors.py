#!/usr/bin/env python3
"""Writes `crates/core/tests/vectors/option_maths.json`, the known answers that `engine-core`'s fixed-point `exp`, `ln`,
normal distribution and option prices are held to.

The reference is mpmath 1.3.0, which is arbitrary-precision floating point (https://mpmath.org), at 60 digits. Each
answer is therefore exact far past the 18 decimals at which the engine computes. Each input is a `Fixed` raw integer
with nine decimals, except the remaining time of a price, which is in milliseconds. Each answer is given as raw
integers at 10^9 (`raw`) and at 10^18 (`wide`). Both are rounded to nearest, with halves rounded up.

The engine rounds halves away from zero, which differs from the reference only for a negative result. The tests in
`crates/core/src/fixed/maths_tests.rs` therefore allow a difference of one unit in a `raw` answer. For `exp` they also
allow a relative difference of 10^-15. They allow larger differences in a `wide` answer.

The script takes its inputs from a fixed seed, so the file is the same on every run. Run it from the repository root,
in a virtualenv outside the repository that has mpmath:

    python -I scripts/option-vectors.py

It does not check the mpmath version. The file records the version as text.
"""
import json
import random
from pathlib import Path

from mpmath import ln, exp, mp, mpf, ncdf, sqrt

mp.dps = 60
UNIT = 10**9
MS_PER_YEAR = 365 * 86_400_000
OUT = Path(__file__).resolve().parent.parent / "crates/core/tests/vectors/option_maths.json"


def rounded(value, scale):
    """`value * scale` rounded to nearest, halves up, as an integer string."""
    return str(int(mp.floor(value * scale + mpf(1) / 2)))


def answer(value):
    return {"raw": rounded(value, UNIT), "wide": rounded(value, 10**18)}


def raw(x):
    return int(mp.floor(mpf(x) * UNIT + mpf(1) / 2))


def black_scholes(kind, spot, strike, vol, ms):
    spot, strike, vol = (mpf(v) / UNIT for v in (spot, strike, vol))
    w = vol * vol * mpf(ms) / MS_PER_YEAR
    if w == 0:
        return max(spot - strike, 0) if kind == "call" else max(strike - spot, 0)
    root = sqrt(w)
    d1 = (ln(spot / strike) + w / 2) / root
    d2 = d1 - root
    if kind == "call":
        return spot * ncdf(d1) - strike * ncdf(d2)
    return strike * ncdf(-d2) - spot * ncdf(-d1)


def main():
    rng = random.Random(640)
    exps = [raw(x) for x in (-22, -21.9, -10, -1, -0.5, -1e-9, 0, 1e-9, 0.5, 1, 2.5, 10, 20, 20.7)]
    exps += [rng.randrange(-21_900_000_000, 20_700_000_000) for _ in range(150)]
    lns = [raw(x) for x in (1e-9, 1e-6, 0.5, 0.999999999, 1, 1.000000001, 2, 10, 1e6, 1e9)]
    lns += [raw(mpf(10) ** (rng.uniform(-9, 9))) for _ in range(150)]
    cdfs = [raw(x) for x in (-9, -8.5, -8.4, -6, -4.000000001, -4, -3.999999999, -1, 0, 1e-9, 1, 3.999999999, 4, 5, 8.4, 8.5, 9)]
    cdfs += [x * 100_000_000 for x in range(-90, 91)]
    cdfs += [rng.randrange(-9_000_000_000, 9_000_000_000) for _ in range(100)]
    prices = []
    for spot in (1, 100, 100_000):
        for _ in range(110):
            strike = max(1, raw(mpf(spot) * mpf(10) ** rng.uniform(-0.5, 0.5)))
            vol = raw(mpf(10) ** rng.uniform(-1.3, 0.45))
            ms = rng.randrange(1, 2 * MS_PER_YEAR)
            prices.append((raw(spot), strike, vol, ms))
    prices += [(raw(1), raw(1), raw(0.6), 7 * 86_400_000), (raw(1), raw(1), 0, 86_400_000), (raw(1), raw(0.5), raw(0.6), 0)]
    # The last minute and the smallest volatilities, where the total volatility is least.
    for spot in (1, 100_000):
        for ms in (1, 2, 10, 1_000, 60_000):
            for vol in (raw(0.2), raw(2)):
                prices.append((raw(spot), raw(spot), vol, ms))
                prices.append((raw(spot), raw(mpf(spot) * mpf("1.0001")), vol, ms))
        prices.append((raw(spot), raw(spot), 1, 7_884_000_000))
        prices.append((raw(spot), raw(spot), 1_000, 86_400_000))
    doc = {
        "reference": "mpmath 1.3.0 at 60 digits, scripts/option-vectors.py",
        "ms_per_year": MS_PER_YEAR,
        "exp": [{"x": str(x), **answer(exp(mpf(x) / UNIT))} for x in exps],
        "ln": [{"x": str(x), **answer(ln(mpf(x) / UNIT))} for x in lns],
        "norm_cdf": [{"x": str(x), **answer(ncdf(mpf(x) / UNIT))} for x in cdfs],
        "price": [
            {
                "spot": str(s), "strike": str(k), "vol": str(v), "remaining_ms": ms,
                "call": answer(black_scholes("call", s, k, v, ms)),
                "put": answer(black_scholes("put", s, k, v, ms)),
            }
            for s, k, v, ms in prices
        ],
    }
    OUT.write_text(json.dumps(doc, indent=0, sort_keys=True) + "\n")
    print(f"wrote {OUT}")


main()

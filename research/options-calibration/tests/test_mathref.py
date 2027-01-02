"""These tests check the reference maths of `opts.mathref` and the vectors that `opts.vectors` builds from it.

They cover known values, the normal CDF against the integral of the density, the inverse relations, put-call parity,
rounding and decimal strings. They also cover the domain, the built and committed vectors, and the scoring of an
implementation.
"""

import json
from decimal import Decimal, getcontext
from pathlib import Path

import mpmath as mp
import pytest

from opts import mathref as ref
from opts import vectors

VECTORS = Path(__file__).resolve().parent.parent / "vectors" / "math_vectors.json"


def test_known_values():
    assert float(ref.exp(1)) == pytest.approx(2.718281828459045, rel=1e-15)
    assert float(ref.ln(2)) == pytest.approx(0.6931471805599453, rel=1e-15)
    assert float(ref.ncdf(0)) == 0.5
    assert float(ref.ncdf(1.96)) == pytest.approx(0.9750021048517795, rel=1e-14)
    # The far tail keeps a relative accuracy of 1e-12.
    assert float(ref.ncdf(-8)) == pytest.approx(6.220960574271786e-16, rel=1e-12)


def test_ncdf_matches_the_integral_of_the_density():
    for d in (-3.0, -0.5, 0.0, 0.7, 2.5):
        integral = mp.quad(lambda x: mp.exp(-x * x / 2) / mp.sqrt(2 * mp.pi), [-mp.inf, d])
        assert abs(ref.ncdf(d) - integral) < mp.mpf(10) ** -40


def test_exp_and_ln_invert_each_other():
    for x in (-25, -1, 0.001, 3, 29):
        assert abs(ref.ln(ref.exp(x)) - x) < mp.mpf(10) ** -50


def test_black_scholes_parity_bounds_and_limits():
    for k, s, t in ((0.8, 0.5, 7 / 365), (1.0, 1.2, 30 / 365), (1.3, 0.3, 1 / 365)):
        c, p = ref.call(k, s, t), ref.put(k, s, t)
        # Call less put is the forward less the strike.
        assert abs((c - p) - (1 - k)) < mp.mpf(10) ** -50
        assert max(1 - k, 0) <= c <= 1 and max(k - 1, 0) <= p <= k
    atm = ref.call(1.0, 0.5, 1 / 365)
    # Near the money, the call price is `sigma sqrt(T) / sqrt(2 pi)`.
    assert float(atm) == pytest.approx(0.3989423 * 0.5 * (1 / 365) ** 0.5, rel=1e-3)
    assert ref.call(1.0, 0.5, 1e-12) < 1e-6


def test_raw_value_rounds_the_value_itself_to_nine_places():
    assert ref.raw9(mp.mpf("0.00000000049")) == 0 and ref.raw9(mp.mpf("0.00000000051")) == 1
    assert ref.raw9(mp.mpf("-0.0000000015000001")) == -2 and ref.raw9(mp.mpf("0.0000000025000001")) == 3
    # Digits past the 18th decide a value that sits just under a tie at nine places.
    assert ref.raw9(mp.mpf("0.0000000014999999999999999999")) == 1
    assert ref.dec(mp.mpf(1) / 3) == "0.333333333333333333"
    assert ref.dec(mp.mpf("0.0000000000000000005000000000001")) == "0.000000000000000001"


def test_domain_follows_the_bounds():
    dom = vectors.domain(0.2, 3.0, 45)
    assert dom["t_min_years"] == pytest.approx(1 / 525_600)
    assert dom["s_max"] == pytest.approx(3.0 * (45 / 365) ** 0.5)


def test_built_vectors_cover_the_domain_and_agree_with_the_reference():
    getcontext().prec = 120
    vec = vectors.build(vectors.domain(0.2, 3.0, 45))
    xs = [float(e["x"]) for e in vec["ncdf"]]
    assert min(xs) <= -40 and max(xs) >= 40 and len(vec["call"]) == len(vec["put"]) > 500
    for e in vec["exp"][::40] + vec["ln"][::30] + vec["ncdf"][::50]:
        assert abs(Decimal(e["y"]) * 10**9 - e["raw"]) <= Decimal("0.5")
    for c, p in zip(vec["call"][::37], vec["put"][::37]):
        k = Decimal(c["strike"])
        assert abs(Decimal(c["y"]) - Decimal(p["y"]) - (1 - k)) < Decimal("1e-17")


@pytest.mark.skipif(not VECTORS.exists(), reason="the committed vectors are written by `run.py mathvec`")
def test_committed_vectors_reproduce():
    vec = json.loads(VECTORS.read_text())
    for name, fn in (("exp", ref.exp), ("ln", ref.ln), ("ncdf", ref.ncdf)):
        for e in vec[name][::7]:
            assert ref.dec(fn(mp.mpf(e["x"]))) == e["y"] and ref.raw9(fn(mp.mpf(e["x"]))) == e["raw"]
    for name, fn in (("call", ref.call), ("put", ref.put)):
        for e in vec[name][::11]:
            v = fn(mp.mpf(e["strike"]), mp.mpf(e["sigma"]), mp.mpf(e["t_years"]))
            assert ref.dec(v) == e["y"] and ref.raw9(v) == e["raw"]


def test_score_finds_a_float_implementation_exact_and_a_coarse_cdf_wanting():
    import math

    vec = vectors.build(vectors.domain(0.2, 3.0, 45))

    def cdf(d):
        return 0.5 * math.erfc(-d / math.sqrt(2))

    def call(k, s, t):
        w = s * math.sqrt(t)
        d1 = (-math.log(k) + w * w / 2) / w
        return cdf(d1) - k * cdf(d1 - w)

    good = vectors.score(vec, {"ncdf": cdf, "exp": math.exp, "ln": math.log, "call": call})
    # The value of `exp(30)` is 1e13, so its accuracy is relative and not absolute.
    assert good["ncdf"][0] < 1e-15 and good["exp"][0] < 1e-3
    assert good["call"][0] < 1e-9
    coarse = vectors.score(vec, {"ncdf": lambda d: 0.5 * (1 + math.tanh(0.7978845608 * d * (1 + 0.044715 * d * d) / 1.41421356))})
    assert coarse["ncdf"][0] > vectors.TARGETS["ncdf"]


def test_decimal_strings_carry_no_exponent():
    for v in ("1e-9", "2.5e-12", "1e13", "-3.2e-7"):
        text = ref.dec(mp.mpf(v))
        assert "e" not in text.lower() and mp.mpf(text) == pytest.approx(mp.mpf(v), abs=1e-18)

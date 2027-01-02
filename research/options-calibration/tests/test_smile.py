"""These tests check the functions of `opts.smile`: the instrument names, the tenor classes, the moneyness and the
fit.
"""

import numpy as np
import pytest

from opts import smile


def synth(atm=60.0, skew=-3.0, curv=4.0, t=7 / 365, n=300, noise=1.0, seed=1, outliers=0):
    rng = np.random.default_rng(seed)
    m = rng.uniform(-2.2, 2.2, n)
    fwd = np.full(n, 50_000.0)
    strike = fwd * np.exp(m * atm / 100 * np.sqrt(t))
    iv = smile.smile(m, atm, skew, curv) + rng.normal(0, noise, n)
    iv[:outliers] += 40.0
    return strike, fwd, iv, np.full(n, t)


def test_parse_instrument_names():
    exp, strike, call = smile.parse("BTC-15SEP20-9375-P")
    assert (strike, call) == (9375.0, False)
    # The expiry is 2020-09-15 at 08:00 UTC.
    assert exp == 1600156800000
    assert smile.parse("ETH-3JAN25-3d5-C")[1] == 3.5
    assert smile.parse("BTC-PERPETUAL") is None


def test_tenor_classes():
    # The expiry is a Friday, and the last Friday of December.
    fri = smile.parse("BTC-25DEC26-90000-C")[0]
    assert smile.tenor_class(fri, fri - 5 * 86_400_000) == "weekly"
    assert smile.tenor_class(fri, fri - 1 * 86_400_000) is None
    assert smile.tenor_class(fri, fri - 30 * 86_400_000) == "monthly"
    # The expiry is a Friday that is not the month's last.
    mid = smile.parse("BTC-4DEC26-90000-C")[0]
    assert smile.tenor_class(mid, mid - 30 * 86_400_000) is None
    thu = smile.parse("BTC-3DEC26-90000-C")[0]
    assert smile.tenor_class(thu, thu - 5 * 86_400_000) is None


def test_fit_recovers_known_smile():
    atm, skew, curv, rmse, n = smile.fit(*synth())
    assert atm == pytest.approx(60.0, abs=0.6)
    assert skew == pytest.approx(-3.0, abs=0.8)
    assert curv == pytest.approx(4.0, abs=1.2)
    assert rmse == pytest.approx(1.0, abs=0.3)
    assert n > 100


@pytest.mark.parametrize("atm,t", [(35.0, 2 / 365), (120.0, 30 / 365), (200.0, 45 / 365)])
def test_fit_recovers_across_levels_and_tenors(atm, t):
    got = smile.fit(*synth(atm=atm, t=t, skew=-2.0, curv=3.0, n=400, noise=0.5))
    assert got[0] == pytest.approx(atm, abs=0.02 * atm)
    assert got[2] == pytest.approx(3.0, abs=1.0)


def test_fit_resists_outliers():
    clean = smile.fit(*synth(outliers=0))
    dirty = smile.fit(*synth(outliers=10))
    assert dirty[0] == pytest.approx(clean[0], abs=1.5)


def test_fit_refuses_thin_or_one_sided_trades():
    strike, fwd, iv, t = synth(n=8)
    assert smile.fit(strike, fwd, iv, t) is None
    strike, fwd, iv, t = synth(n=300)
    # Only trades far from the forward are kept, so none is near it.
    far = np.abs(np.log(strike / fwd)) > 0.12
    assert smile.fit(strike[far], fwd[far], iv[far], t[far]) is None
    assert smile.fit(strike, fwd, np.full_like(iv, np.nan), t) is None


def test_moneyness_is_in_standard_deviations():
    assert smile.moneyness(50_000 * np.exp(0.1), 50_000, 50.0, 1.0) == pytest.approx(0.1 / 0.5)

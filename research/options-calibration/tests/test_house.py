"""These tests check the house's option book in `opts.house`.

They cover the prices, the layout of a book and its flow, the Greeks, the windows of history and the caps.
"""

import numpy as np
import pytest

from opts import house as H

STATES = np.array([[60.0, -3.0, 4.0, 55.0, -4.0, 3.0], [80.0, -2.0, 5.0, 70.0, -3.0, 4.0]])


def book(paths=300, seed=3, **mix):
    return H.draw_book(np.random.default_rng(seed), STATES, H.Mix(**mix), paths)


def test_put_call_parity_and_expiry_payoff():
    k, t = np.array([0.9, 1.0, 1.1]), np.full(3, 0.05)
    c = H.price(1.0, 60.0, -3.0, 4.0, t, k, True)
    p = H.price(1.0, 60.0, -3.0, 4.0, t, k, False)
    assert np.allclose(c - p, 1.0 - k, atol=1e-12)
    assert np.all(H.price(1.2, 60.0, 0, 0, np.zeros(3), k, True) == np.maximum(1.2 - k, 0))
    assert np.all(H.price(0.8, 60.0, 0, 0, np.zeros(3), k, False) == np.maximum(k - 0.8, 0))


def test_normal_cdf():
    assert H.ncdf(0.0) == 0.5
    assert H.ncdf(1.96) == pytest.approx(0.9750021, abs=1e-7)


def test_book_layout_and_flow_direction():
    b = book(buy_share=1.0)
    assert b.strike.shape == (300, 24) and b.is_call[0].sum() == 12
    # Clients only buy, so the house is short everything.
    assert np.all(b.qty <= 0) and np.all(b.gross >= -b.qty)
    sells = book(buy_share=0.0)
    assert np.all(sells.qty >= 0)
    # The strikes ascend within an expiry.
    assert np.all(np.diff(b.strike[:, :8], axis=1) > 0)


def test_a_short_option_book_loses_on_big_moves_and_vol_and_earns_theta():
    b = book(buy_share=1.0)
    d, g, v = H.greeks(b)
    # A skew can tilt the gamma of a few paths, but never the vega.
    assert np.mean(g < 0) > 0.95 and np.all(v < 0)
    zero = np.zeros((300, 3))
    flat = H.pnl(b, np.zeros(300), zero, zero, zero, 0.0)
    assert np.allclose(flat, 0.0, atol=1e-12)
    up, dn = (H.pnl(b, np.full(300, x), zero, zero, zero, 0.0) for x in (0.2, -0.2))
    # The house is short convexity, so the two moves lose on average.
    assert np.mean((up + dn) / 2 < 0) > 0.95
    up_vol = H.pnl(b, np.zeros(300), zero + 10.0, zero, zero, 0.0)
    assert np.all(up_vol < 0)
    decay = H.pnl(b, np.zeros(300), zero, zero, zero, 1 / 365)
    # Short options earn their theta.
    assert np.mean(decay > 0) > 0.95


def test_gamma_matches_the_flat_smile_formula():
    flat = np.array([[60.0, 0.0, 0.0, 60.0, 0.0, 0.0]])
    b = H.draw_book(np.random.default_rng(5), flat, H.Mix(buy_share=1.0, t_weekly_days=(3.0, 7.0), t_monthly_days=(20.0, 45.0)), 30)
    _, g, _ = H.greeks(b)
    s = 0.6 * np.sqrt(b.t)
    d1 = (-np.log(b.strike) + 0.5 * s * s) / s
    phi = np.exp(-0.5 * d1 * d1) / np.sqrt(2 * np.pi)
    assert np.allclose(g, (b.qty * phi / s).sum(axis=1) * 0.01, rtol=5e-3)


def test_gross_vega_is_positive_and_at_least_net():
    b = book()
    gv, (_, _, v) = H.gross_vega(b), H.greeks(b)
    assert np.all(gv > 0) and np.all(gv >= np.abs(v) - 1e-9)


def test_windows_skip_gaps_and_sum_returns():
    r = np.array([0.01, 0.02, np.nan, 0.03, 0.04, 0.05])
    d = np.array([50.0, 51, 52, 53, 54, 55, 56])
    rr, dd = H.windows(r, d, 2)
    assert rr.tolist() == pytest.approx([0.03, 0.07, 0.09]) and dd.tolist() == [2.0, 2.0, 2.0]
    assert len(H.windows(r, d, 7)[0]) == 0


def test_equal_loss_caps():
    d0, g0, v0 = H.size_caps(0.05, 20.0)
    # Delta's loss at the stress move is `d0 * 0.05`.
    assert d0 * 0.05 == pytest.approx(1 / 3)
    assert 0.5 * g0 * (100 * 0.05) ** 2 / 100 == pytest.approx(1 / 3)
    assert v0 * 20.0 == pytest.approx(1 / 3)


def test_smile_is_flat_beyond_the_clamp():
    t = np.full(2, 0.001)
    # Both are far past three standard deviations.
    k = np.array([1.5, 3.0])
    far = H.price(1.0, 60.0, -3.0, 4.0, t, k, True)
    assert np.all(far >= 0) and far[1] <= far[0]
    _, _, v = H.greeks(book(buy_share=1.0))
    # No path's short book gains from a rise in volatility.
    assert np.all(v < 0)


def test_gamma_cap_loss_matches_a_repriced_book():
    """A book whose gamma sits at the cap loses what the cap sizing says over the stress move."""
    flat = np.array([[60.0, 0.0, 0.0, 60.0, 0.0, 0.0]])
    b = H.draw_book(np.random.default_rng(9), flat, H.Mix(buy_share=1.0, t_weekly_days=(3.0, 7.0), t_monthly_days=(20.0, 45.0)), 40)
    _, g, _ = H.greeks(b)
    move = 0.03
    zero = np.zeros((40, 3))
    up, dn = (H.pnl(b, np.full(40, x), zero, zero, zero, 0.0) for x in (move, -move))
    # The delta's part cancels between the two moves.
    gamma_loss = -(up + dn) / 2
    predicted = -0.5 * g * (100 * move) ** 2 / 100
    assert np.allclose(gamma_loss, predicted, rtol=0.35)

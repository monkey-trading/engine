"""Tests the model's copies of the engine rules against hand-worked cases.

Several cases come from the engine's own tests, which the comments name.
"""

import numpy as np
import pytest

from model import accounting


def test_profit_fee_is_ten_percent_of_gains_and_nothing_on_losses():
    # This case is the engine test `profit_fee_only_on_gains` in `crates/core/src/execution/tests.rs`.
    assert accounting.profit_fee(100.0) == pytest.approx(10.0)
    assert accounting.profit_fee(-100.0) == 0.0
    assert accounting.profit_fee(0.0) == 0.0


def test_closeout_trigger_puts_equity_at_half_the_margin():
    # The account has a balance of 1,000 and is long 0.09 BTC at 100,000, with 10% margin. The engine test in
    # `crates/core/tests/risk.rs` uses the same account.
    balance, notional = 1_000.0, 9_000.0
    x = accounting.closeout_trigger(1, balance / notional, 0.10)
    equity = balance + notional * (x - 1)
    margin = 0.10 * notional * x
    assert equity == pytest.approx(0.5 * margin)
    # At the maximum leverage of 200:1, a long closes out after a 0.2506% fall and a short after a 0.2494% rise.
    # The two differ because the margin requirement moves with the mark.
    for side, move in ((1, -0.002506), (-1, 0.002494)):
        x = accounting.closeout_trigger(side, 0.005, 0.005)
        equity = 0.005 + side * (x - 1)
        assert equity == pytest.approx(0.5 * 0.005 * x)
        assert x - 1 == pytest.approx(move, abs=1e-6)


def test_closeout_fills_at_the_open_after_a_gap_and_at_the_trigger_otherwise():
    trigger = 0.997
    assert accounting.closeout_fill(1, trigger, 0.99, 0.98) == pytest.approx(0.99)
    assert accounting.closeout_fill(1, trigger, 1.0, 0.99) == pytest.approx(trigger)
    assert np.isnan(accounting.closeout_fill(1, trigger, 1.0, 0.998))
    assert accounting.closeout_fill(-1, 1.003, 1.01, 1.02) == pytest.approx(1.01)
    assert accounting.closeout_fill(-1, 1.003, 1.0, 1.005) == pytest.approx(1.003)


def test_negative_balance_protection_writes_off_the_loss_past_the_balance():
    # This case follows the engine test in `crates/core/tests/risk.rs`. A 20% gap on 0.09 BTC loses 1,800 on a
    # balance of 1,000. The engine books 803.6 of bad debt, because the close-out also pays a 5 bps stress spread,
    # which is 3.6. The model omits that spread, so it books 800.
    pnl = accounting.realised_pnl(1, 0.8)
    fee, bad, proceeds = accounting.settle(pnl, 1_000.0 / 9_000.0)
    assert (-pnl + fee - bad) * 9_000 == pytest.approx(1_000.0)  # The house keeps the balance.
    assert bad * 9_000 == pytest.approx(800.0)
    assert proceeds == 0.0
    fee, bad, proceeds = accounting.settle(accounting.realised_pnl(-1, 0.97), 0.01)
    assert (fee, bad, proceeds) == (pytest.approx(0.003), 0.0, pytest.approx(0.037))


def test_financing_moves_the_balance_that_negative_balance_protection_protects():
    # The engine debits financing at each rollover (`crates/core/src/funds.rs`). A charge leaves less balance to
    # lose, so more of a loss is bad debt. A credit leaves more balance, so less of the loss is bad debt.
    pnl = accounting.realised_pnl(1, 0.98)  # The loss is 0.02 on a balance of 0.01.
    assert accounting.settle(pnl, 0.01, 0.001)[1] == pytest.approx(0.011)
    assert accounting.settle(pnl, 0.01, -0.001)[1] == pytest.approx(0.009)
    assert accounting.settle(pnl, 0.01, 0.0)[1] == pytest.approx(0.01)


def test_a_quoted_market_converts_its_pnl_at_the_fill_fx():
    assert accounting.realised_pnl(1, 1.01, 1.1) == pytest.approx(0.011)
    assert accounting.realised_pnl(-1, 1.0, 1.1) == 0.0  # A currency move alone moves nothing.


def test_financing_charges_longs_benchmark_plus_markup_and_shorts_markup_minus_benchmark():
    # The benchmark rate is 3.87%, the index markup is 2.5% and the day basis is 360. The notional is 1,000,000, and
    # the charge is for one rollover.
    assert accounting.daily_financing(1, 1_000_000, 387, 250, 360) == pytest.approx(176.94, abs=0.01)
    assert accounting.daily_financing(-1, 1_000_000, 387, 250, 360) == pytest.approx(-38.06, abs=0.01)


def test_exposure_cap_is_the_larger_of_the_nav_share_and_the_floor():
    assert accounting.exposure_cap(-5_000_000, 5000, 1_000_000) == 1_000_000
    assert accounting.exposure_cap(10_000_000, 5000, 1_000_000) == 5_000_000


def test_an_order_that_shrinks_the_exposure_fills_whatever_its_size():
    # This case follows `check_risk` in `crates/core/src/execution/risk.rs`. Clients are net short 80k under a cap
    # of 100k. A buy of 150k leaves them 70k long, which is less exposure than before, so the buy fills. A buy fills
    # up to 180k, and a sell fills up to 20k.
    long_room, short_room = accounting.order_room(-80e3, 100e3, 1e12)
    assert (long_room, short_room) == (pytest.approx(180e3), pytest.approx(20e3))
    # When the exposure is past the cap, as after NAV falls, an order may still cut the exposure to its mirror image.
    assert accounting.order_room(-150e3, 100e3, 1e12) == (pytest.approx(300e3), 0.0)
    # The room that the other markets leave under the total cap limits an order that grows the exposure.
    assert accounting.order_room(0.0, 100e3, 30e3) == (pytest.approx(30e3), pytest.approx(30e3))
    assert accounting.order_room(0.0, 0.0, 0.0) == (0.0, 0.0)


def test_accepted_share_fills_the_reducing_side_and_the_crowded_side_up_to_the_cap():
    long_ok, short_ok = accounting.accepted_share(0.0, 100.0, 150.0, 20.0)
    assert (long_ok, short_ok) == (pytest.approx(120 / 150), 1.0)
    long_ok, short_ok = accounting.accepted_share(-90.0, 100.0, 0.0, 50.0)
    assert (long_ok, short_ok) == (1.0, pytest.approx(10 / 50))
    long_ok, short_ok = accounting.accepted_share(150.0, 100.0, 10.0, 0.0)  # The exposure is already past the cap.
    assert (long_ok, short_ok) == (0.0, 1.0)
    assert accounting.accepted_share(0.0, 100.0, 50.0, 40.0) == (1.0, 1.0)


# A hold-time fee schedule, given as the points of the engine's table. Each point is a hold in seconds and the fee at
# that hold as a share of the gain.
D3 = ((1.0, 1.0), (2.0, 0.9083), (4.0, 0.8166), (7.5, 0.7335), (15.0, 0.6418), (30.0, 0.55), (60.0, 0.4583),
      (120.0, 0.3666), (240.0, 0.2749), (450.0, 0.1918), (900.0, 0.10))


def test_hold_fee_is_the_engines_table_above_the_discounted_base():
    fee = accounting.HoldFee(points=D3)
    assert float(fee.bps(0.2)) == 10_000  # A hold at or below the first hold pays the first fee.
    assert float(fee.bps(1.5)) == 9_542  # The fee is 9,541.5 between the first two points, rounded up.
    assert float(fee.bps(29.999)) == 5_501  # Truncating the fee would put it below the curve.
    assert float(fee.bps(899.999)) == 1_001
    assert float(fee.bps(900.0)) == accounting.PROFIT_FEE_BPS  # The curve is zero at the last hold, so the base fee applies alone.
    tier3 = accounting.HoldFee(points=D3, discount=0.2)
    assert float(tier3.bps(899.0)) > 1_000 and float(tier3.bps(900.0)) == 800 and float(tier3.bps(7200.0)) == 800
    raised = accounting.HoldFee(points=D3, base_bps=1_500, discount=0.2)
    assert float(raised.bps(3600.0)) == 1_200
    assert float(raised.bps(300.0)) == float(fee.bps(300.0)) > 1_200


def test_hold_fee_in_logs_is_623s_family_and_none_is_the_standard_fee():
    fee = accounting.HoldFee(points=((300.0, 1.0), (1800.0, 0.1)), interp="log")
    assert accounting.fee_bps_at(None, 5.0) == accounting.PROFIT_FEE_BPS
    assert float(accounting.fee_bps_at(fee, 10.0)) == pytest.approx(10_000)
    assert float(accounting.fee_bps_at(fee, (300.0 * 1800.0) ** 0.5)) == pytest.approx(5_500)
    assert float(accounting.fee_bps_at(fee, 7200.0)) == pytest.approx(accounting.PROFIT_FEE_BPS)


def test_settle_charges_the_fee_it_is_given_on_the_pnl_after_the_spread():
    fee, bad, proceeds = accounting.settle(np.array([2.0]), np.array([1.0]), fee_bps=5_000)
    assert fee[0] == pytest.approx(1.0)
    assert bad[0] == 0.0
    assert proceeds[0] == pytest.approx(2.0)
    # Both fills' spreads, 0.5 in total, came off the price, so the fee is on 1.5. The house booked the spread at the
    # open, so the account's proceeds are its balance plus its price gain, less the fee.
    fee, bad, proceeds = accounting.settle(np.array([2.0, 0.3]), np.array([1.0, 1.0]), fee_bps=5_000, spread_cost=0.5)
    assert fee == pytest.approx([0.75, 0.0])
    assert proceeds == pytest.approx([2.25, 1.3])


# The spread bands of BTC-USD in the genesis. Each band is an upper notional limit and a spread in basis points.
BTC_BANDS = ((2e6, 2.0), (1e7, 4.0), (None, 8.0))


@pytest.mark.parametrize("notional, bps", [(0.0, 2.0), (1e6, 2.0), (2e6, 2.0), (5e6, (2e6 * 2 + 3e6 * 4) / 5e6),
                                           (2e7, (2e6 * 2 + 8e6 * 4 + 1e7 * 8) / 2e7)])
def test_staircase_rate_charges_each_slice_of_the_position_at_its_band(notional, bps):
    # This case follows `spread_staircase` in `crates/core/src/spread_tier.rs`. A fill that opens $5M of BTC-USD
    # from flat pays 2 bps on the first $2M and 4 bps on the next $3M. That is 3.2 bps of its notional.
    assert float(accounting.staircase_rate(notional, BTC_BANDS)) == pytest.approx(bps)


def test_staircase_rate_never_falls_with_the_position():
    rates = accounting.staircase_rate(np.geomspace(1.0, 1e9, 200), BTC_BANDS)
    assert (np.diff(rates) >= -1e-12).all()
    assert rates[-1] < 8.0

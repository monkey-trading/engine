"""Tests the simulation's accounting on one deterministic week of one market, quoted in USD or in another currency.

The history is a single week, so every path replays it. Each hour, 1 USD of margin opens a long at 200:1. That is
200 of notional with a balance of 1. The model closes the long an hour later.
"""

import numpy as np
import pytest

from model import accounting, holdfee, prices, simulate
from model import flow as model_flow
from model.flow import Flow, FlowClass

LEVERAGE = 200.0
# A size profile in which every order fits any positive room.
TINY_ORDERS = (np.array([1e-6, 1e9]), np.array([1.0, 1.0]))


def bars(gap_at: int | None = None, gap: float = 0.0, fx_gap_at: int | None = None, fx_gap: float = 0.0, closed: tuple = (), hour_moves: dict | None = None) -> np.ndarray:
    """Returns one week of a flat market in column 0 and of its FX market in column 1.

    Each market has an optional gap at the open of one hour. The market's hours in `closed` are closed. `hour_moves`
    maps an hour to the (high, low, close) log moves of the market's bar against its open.
    """
    b = np.zeros((prices.WEEK, 2, 4), dtype=np.int32)
    for hour, (high, low, close) in (hour_moves or {}).items():
        b[hour, 0, 1:] = [round(high * 1e6), round(low * 1e6), round(close * 1e6)]
    for hour in closed:
        b[hour, 0] = prices.CLOSED
    if gap_at is not None:
        b[gap_at, 0, 0] = round(np.log1p(gap) * 1e6)
    if fx_gap_at is not None:
        b[fx_gap_at, 1, 0] = round(np.log1p(fx_gap) * 1e6)
    return b


def market(fin: float = 0.0, quoted_in_fx: bool = False, fin_short: float | None = None, self_quoted: bool = False) -> simulate.Markets:
    """Returns the market under test.

    With `quoted_in_fx`, the market converts to USD at column 1's price. With `self_quoted`, it converts at the
    reciprocal of its own price, as USD-JPY does.
    """
    return simulate.Markets(
        symbols=["TEST"],
        margin_rate=np.array([1 / LEVERAGE]),
        schedule=["S"],
        cap_bps=np.array([5000]),
        total_cap_bps=20000,
        fin_long=np.array([fin]),
        fin_short=np.array([fin if fin_short is None else fin_short]),
        mix=np.array([1.0]),
        open_hours_per_week=np.array([168.0]),
        columns=np.array([0]),
        fx_columns=np.array([0 if self_quoted else 1 if quoted_in_fx else -1]),
        fx_invert=np.array([self_quoted]),
    )


def flow(kind: str = "directional", hold_h: int = 1, mean_hold_h: float | None = None, long_share: float = 1.0) -> Flow:
    mean = float(hold_h) if mean_hold_h is None else mean_hold_h
    return Flow(
        classes=[FlowClass(kind=kind, hold_h=hold_h, bucket=0, margin_share=1.0, mean_hold_h=mean, mean_sqrt_hold_h=np.sqrt(mean), long_share=long_share)],
        leverage={(k, m, "S"): np.array([LEVERAGE]) for k in simulate.KINDS for m in ("capped", "relative")},
        daily_margin=np.array([24.0]),
        sizes={(k, m, "S"): TINY_ORDERS for k in simulate.KINDS for m in ("capped", "relative")},
        long_share_ar1=0.0,
        long_share_resid_sd=0.0,
        long_share_slope=0.0,
    )


def run(b, m, f, floor=1e12, total_floor=1e12, **overrides):
    settings = dict(paths=1, batch_paths=1, days=7, block_weeks=1, demean=False, withdraw_on_exit=0.0, idle_withdraw_per_day=0.0, run_withdraw_per_day=0.0)
    scenario = simulate.Scenario(**(settings | overrides))
    out = simulate.run_batch(scenario, m, b, f, np.array([[floor]]), np.array([total_floor]), seed=0, n_paths=1)
    return {k: v[0, 0] if np.ndim(v) >= 2 else v for k, v in out.items()}


def test_a_flat_path_conserves_cash():
    out = run(bars(), market(), flow())
    assert out["nav_end"] == pytest.approx(0.0, abs=1e-9)
    assert out["fee"] == out["bad_debt"] == out["financing"] == 0.0
    assert out["refused"] == 0.0
    assert float(out["identity_gap"]) < 1e-9
    # Margin is recycled. The first hour's deposit funds every later position.
    assert out["deposits"] == pytest.approx(1.0)


def test_financing_is_the_only_income_on_a_flat_path():
    rate = 1e-4
    out = run(bars(), market(fin=rate), flow())
    # 200 of notional is open across each 22:00 rollover, and the week has 7 rollovers.
    assert out["financing"] == pytest.approx(7 * 200 * rate)
    assert out["nav_end"] == pytest.approx(out["financing"])


def test_a_gap_through_the_balance_is_bad_debt():
    out = run(bars(gap_at=50, gap=-0.01), market(), flow())
    # The long opened at hour 49 is closed out at the 1% gap. It loses its balance of 1, and the other 1 of its loss
    # of 2 is written off.
    assert out["bad_debt"] == pytest.approx(1.0, rel=1e-4)
    assert out["mint_basis"] == pytest.approx(1.0, rel=1e-4)
    assert out["nav_end"] == pytest.approx(1.0, rel=1e-4)
    assert out["fee"] == 0.0


def test_a_winning_close_pays_the_profit_fee():
    out = run(bars(gap_at=50, gap=0.01), market(), flow())
    # The long opened at hour 49 closes at hour 50, 1% up. Its gain of 2 pays a fee of 0.2.
    assert out["fee"] == pytest.approx(0.2, rel=1e-4)
    assert out["nav_end"] == pytest.approx(-1.8, rel=1e-4)


def test_the_cap_refuses_the_crowded_side_past_the_floor():
    out = run(bars(), market(), flow(), floor=100.0)
    # Each hour wants 200 of long notional against a cap of 100 at zero NAV, so half is rejected. The same holds in
    # the first week.
    assert out["refused"] / out["desired"] == pytest.approx(0.5)
    assert out["refused_week1"] / out["desired_week1"] == pytest.approx(0.5)


def test_a_pair_never_moves_exposure_and_gaps_cost_the_house():
    out = run(bars(gap_at=50, gap=-0.01), market(), flow("hedged"))
    assert out["max_gross_exposure"] == 0.0
    # Each leg has a notional of 100. The long loses its balance of 0.5, and 0.5 more is bad debt. The short gains 1
    # and pays a fee of 0.1.
    assert out["bad_debt"] == pytest.approx(0.5, rel=1e-4)
    assert out["fee"] == pytest.approx(0.1, rel=1e-4)
    assert out["nav_end"] == pytest.approx(-0.4, rel=1e-4)


def test_a_shortfall_queues_the_withdrawal_the_vault_cannot_pay():
    out = run(bars(gap_at=50, gap=0.01), market(), flow(), withdraw_on_exit=1.0)
    # The winner is owed 2.8, which is its balance of 1 plus a net profit of 1.8. Its 1 funds the next position, and
    # the vault holds that position's 1. The vault therefore pays 1, and the other 0.8 waits.
    assert out["queued"]
    assert out["max_queue"] == pytest.approx(0.8, rel=1e-4)
    assert float(out["identity_gap"]) < 1e-9


def test_the_shortfall_is_house_cash_below_client_balances():
    # After the winning close, the house has paid out 1.8 that it did not have.
    out = run(bars(gap_at=50, gap=0.01), market(), flow())
    assert out["min_cash"] == pytest.approx(-1.8, rel=1e-4)
    assert run(bars(), market(), flow())["min_cash"] == pytest.approx(0.0, abs=1e-12)


def test_nothing_opens_without_room_under_a_cap():
    # At zero NAV and a zero floor, every cap is zero, so no order of any size fits.
    for kind in ("directional", "hedged"):
        out = run(bars(gap_at=50, gap=-0.01), market(), flow(kind), floor=0.0)
        assert out["deposits"] == 0.0
        assert out["nav_end"] == 0.0
    assert run(bars(), market(), flow(), floor=0.0)["refused"] / run(bars(), market(), flow(), floor=0.0)["desired"] == pytest.approx(1.0)


def test_orders_that_would_take_the_exposure_past_the_cap_are_refused():
    # Half the margin is in orders of 200 of notional, and half is in orders of 2,000. Under a cap of 1,000, only the
    # small orders can fill.
    sizes = (np.array([199.9, 200.0, 1999.9, 2000.0]), np.array([0.0, 0.5, 0.5, 1.0]))
    f = flow()
    f.sizes = {key: sizes for key in f.sizes}
    out = run(bars(), market(), f, floor=1000.0)
    assert out["refused"] / out["desired"] == pytest.approx(0.5)


def test_a_currency_move_alone_leaves_a_quoted_position_flat():
    # A position is settled in its quote currency, so it carries FX risk on its PnL only and not on its notional.
    out = run(bars(fx_gap_at=50, fx_gap=0.10), market(quoted_in_fx=True), flow())
    assert out["nav_end"] == pytest.approx(0.0, abs=1e-9)
    assert out["fee"] == 0.0


def test_a_quoted_gain_converts_at_the_fx_of_the_fill():
    out = run(bars(gap_at=50, gap=0.01, fx_gap_at=50, fx_gap=0.10), market(quoted_in_fx=True), flow())
    # The long opened at hour 49 gains 1% of 200 in the quote currency. That gain is worth 2.2 at the new FX rate.
    assert out["fee"] == pytest.approx(0.22, rel=1e-4)
    assert out["nav_end"] == pytest.approx(-1.98, rel=1e-4)


def test_a_stronger_quote_currency_brings_a_close_out_forward():
    # A 200:1 long that falls 0.23% in its quote currency keeps 0.27% of equity against a close-out level of 0.25%.
    # If the quote currency is 10% stronger in USD, the fall becomes 0.253% and the requirement rises by 10%. The
    # same bar then closes the position out.
    def paths(fx_move: float) -> prices.Paths:
        ones = np.ones((1, 3, 1))
        low = ones.copy()
        low[0, 1, 0] = 1 - 0.0023
        fx = ones.copy()
        fx[0, 1:, 0] = 1 + fx_move
        return prices.Paths(ones, ones, low, ones, np.ones((1, 3, 1), dtype=bool), np.zeros((1, 3, 1)), fx)

    balance, margin_rate = np.array([[0.005]]), np.array([0.005])
    assert simulate.first_crossings(paths(0.0), balance, margin_rate, 2)[0, 0, 0, 0, 0] == 0
    assert simulate.first_crossings(paths(0.10), balance, margin_rate, 2)[0, 0, 0, 0, 0] == 1
    # The fill price of the close-out uses the same scaled balance.
    x = accounting.closeout_trigger(1, 0.005 / 1.1, 0.005)
    assert 0.005 + (x - 1) * 1.1 == pytest.approx(0.5 * 0.005 * x * 1.1)


def test_the_cap_measures_a_quoted_market_in_usd():
    # Positions held for 4 hours carry their exposure into later cap checks. Valued in USD, a position that opens
    # after the currency gains 10% fills the cap of 100 as it would with no currency move.
    quoted = run(bars(fx_gap_at=10, fx_gap=0.10), market(quoted_in_fx=True), flow(hold_h=4), floor=100.0)
    usd = run(bars(), market(), flow(hold_h=4), floor=100.0)
    assert usd["refused"] / usd["desired"] > 0.5
    assert quoted["refused"] == pytest.approx(usd["refused"])


def test_churn_pays_the_fee_on_its_expected_gain_and_its_dues_are_funded():
    # Every hour ranges 1% either side of its open. Churn that is held for a quarter hour pays 10% of its expected
    # gain.
    moves = {h: (0.01, -0.01, 0.0) for h in range(prices.WEEK)}
    out = run(bars(hour_moves=moves), market(), flow(hold_h=0, mean_hold_h=0.25))
    sigma = 0.02 / np.sqrt(4 * np.log(2))
    expected = 0.1 * simulate.GAIN_PER_SD * sigma * np.sqrt(0.25) * 200 * prices.WEEK
    assert out["fee"] == pytest.approx(expected, rel=1e-6)
    assert out["deposits"] == pytest.approx(expected, rel=1e-6)  # Churners bring the cash that they pay.
    assert float(out["identity_gap"]) < 1e-9


def test_churn_open_notional_takes_the_hours_move():
    # Long churn is held for half an hour, at 200 of notional an hour. The 1% rise inside hour 50 costs the house 1,
    # less the fee that churn pays on its expected gain.
    out = run(bars(hour_moves={50: (0.01, 0.0, np.log(1.01))}), market(), flow(hold_h=0, mean_hold_h=0.5))
    assert out["nav_end"] == pytest.approx(-0.5 * 200 * 0.01 + out["fee"], rel=1e-4)  # The bars hold values in millionths, so the comparison has a tolerance.


def test_the_total_cap_cuts_growth_past_its_room():
    out = run(bars(), market(), flow(), floor=1e12, total_floor=100.0)
    assert out["refused"] / out["desired"] == pytest.approx(0.5)


def test_exiting_before_a_closure_avoids_its_reopening_gap():
    # The market is closed from hour 30 to hour 40 and reopens 1% down. If the longs are held through the closure,
    # the 4-hour longs opened at hours 26 to 29 all lose their balance to the gap. If they exit before the closure,
    # only the one opened at hour 29 does.
    b = bars(gap_at=41, gap=-0.01, closed=tuple(range(30, 41)))
    through = run(b, market(), flow(hold_h=4))
    before = run(b, market(), flow(hold_h=4), hold_through_closures=False)
    assert through["bad_debt"] == pytest.approx(4.0, rel=1e-3)
    assert before["bad_debt"] == pytest.approx(1.0, rel=1e-3)


def test_pairs_held_through_a_closure_lose_the_gap_past_their_balance():
    # Pairs at 200:1 opened at hour 29, which is the last hour before a closure. On a 1% reopening gap, they lose
    # 0.5% of each leg past the loser's balance. Each leg is half of the stressed share of the hedged margin accepted
    # over about the past week. That margin is 1 an hour, decaying with a time constant of one week.
    b = bars(gap_at=41, gap=-0.01, closed=tuple(range(30, 41)))
    base = run(b, market(), flow("hedged"))
    stressed = run(b, market(), flow("hedged"), gap_pair_share=0.5)
    decay = np.exp(-1 / prices.WEEK)
    week_margin = (1 - decay**29) / (1 - decay)
    leg = 0.5 * week_margin / 2 * LEVERAGE
    assert stressed["bad_debt"] - base["bad_debt"] == pytest.approx(leg * 0.005, rel=1e-4)
    # Under a cap of 1,000, half of the orders fit. Half of the past week's margin was therefore accepted, and half
    # of the stressed pairs fit now. The stress is a quarter of the uncapped stress.
    sizes = (np.array([199.9, 200.0, 1999.9, 2000.0]), np.array([0.0, 0.5, 0.5, 1.0]))
    f = flow("hedged")
    f.sizes = {key: sizes for key in f.sizes}
    capped = run(b, market(), f, floor=1000.0, gap_pair_share=0.5)["bad_debt"] - run(b, market(), f, floor=1000.0)["bad_debt"]
    assert capped == pytest.approx(0.25 * leg * 0.005, rel=1e-4)


def test_margin_in_positions_matches_the_positions_left_open():
    out = run(bars(), market(), flow(hold_h=4))
    assert out["in_positions_end"] == pytest.approx(4.0)  # The four cohorts opened at hours 164 to 167 are still open.


def test_financing_is_charged_at_each_rollover_on_the_marked_notional():
    # The longs are held for 4 hours, at 200 each, and the price rises 10% at hour 20. At the 22:00 rollover, the two
    # longs opened before the rise are worth 220 each, and the two opened after it are worth 200 each. At each of
    # the six later rollovers, four positions of 200 are open.
    rate = 1e-4
    out = run(bars(gap_at=20, gap=0.10), market(fin=rate), flow(hold_h=4))
    assert out["financing"] == pytest.approx((2 * 220 + 2 * 200 + 6 * 4 * 200) * rate, rel=1e-6)


def test_an_order_that_shrinks_the_exposure_fits_whatever_its_size():
    # Half the margin is in orders of 200, and half is in orders of 2,000, under a cap of 1,000. Clients are net
    # short 800. Buys fit up to 1,800 and sells fit up to 200, so half of each fits. The same holds for pairs and for
    # single orders.
    sizes = (np.array([199.9, 200.0, 1999.9, 2000.0]), np.array([0.0, 0.5, 0.5, 1.0]))
    f = flow()
    f.sizes = {key: sizes for key in f.sizes}
    cap, total_cap = np.full((1, 1, 1), 1000.0), np.full((1, 1), 1e12)
    fits = simulate.order_fits(np.full((1, 1, 1), -800.0), cap, total_cap, f, "capped", ["S"])
    assert fits["long"][0, 0, 0] == fits["short"][0, 0, 0] == fits["pair"][0, 0, 0] == pytest.approx(0.5)
    # Clients are net short 1,100, which is past the cap. A buy of 2,000 leaves clients 900 long, which is less
    # exposure than before. Every buy therefore fits, and no sell fits. A pair is rejected, whichever leg its
    # accounts open first. The engine checks each leg in turn, and the returning leg lands the exposure back at
    # -1,100, which is past the cap. This follows `check_risk` in `crates/core/src/execution/risk.rs`.
    fits = simulate.order_fits(np.full((1, 1, 1), -1100.0), cap, total_cap, f, "capped", ["S"])
    assert fits["long"][0, 0, 0] == 1.0
    assert fits["short"][0, 0, 0] == fits["pair"][0, 0, 0] == 0.0


def test_a_pair_past_the_cap_is_refused_whichever_leg_opens_first():
    # The house reaches a state with |exposure| > cap when NAV falls and the caps shrink below the exposure. From
    # that state, the engine rejects a symmetric pair in either order. The restoring leg's fill leaves the exposure
    # no larger, but the returning leg's fill lands the exposure back past the cap.
    f = flow("hedged")
    f.sizes = {key: TINY_ORDERS for key in f.sizes}
    cap, total_cap = np.full((1, 1, 1), 1000.0), np.full((1, 1), 1e12)
    for exposure in (-1100.0, 1100.0):
        fits = simulate.order_fits(np.full((1, 1, 1), exposure), cap, total_cap, f, "capped", ["S"])
        assert fits["pair"][0, 0, 0] == 0.0
    fits = simulate.order_fits(np.full((1, 1, 1), -800.0), cap, total_cap, f, "capped", ["S"])
    assert fits["pair"][0, 0, 0] == 1.0


def test_a_pair_checks_the_total_cap_with_the_other_markets_gross():
    # The first of two markets is net short 800, and the second is long 300. The market caps do not bind, and the
    # total cap is 1,300. The returning leg is checked with the first leg on the books. The pair therefore fits
    # while 800 + 300 stays within the total cap, and it does not fit when the total cap is 1,000.
    f = flow("hedged")
    f.sizes = {key: TINY_ORDERS for key in f.sizes}
    exposure = np.array([[[-800.0], [300.0]]])
    cap = np.full((1, 2, 1), 1e12)
    fits = simulate.order_fits(exposure, cap, np.full((1, 1), 1300.0), f, "capped", ["S", "S"])
    assert fits["pair"][0, 0, 0] == 1.0
    fits = simulate.order_fits(exposure, cap, np.full((1, 1), 1000.0), f, "capped", ["S", "S"])
    assert fits["pair"][0, 0, 0] == 0.0


def test_pairs_stop_opening_once_the_exposure_is_past_the_cap():
    # Longs that are held for a day push the exposure to the floor of 1,000. A 10% rise at hour 10 lifts the
    # exposure to 1,100, which is past the cap. From that hour, the engine rejects every order that does not shrink
    # the exposure, including both legs of any pair, whichever opens first. The rejections last until the day ends,
    # and no position exits before then.
    b = bars(gap_at=10, gap=0.10)
    f = flow(hold_h=24)
    f.classes = f.classes + [FlowClass(kind="hedged", hold_h=1, bucket=0, margin_share=1.0, mean_hold_h=1.0, mean_sqrt_hold_h=1.0, long_share=0.5)]
    out = run(b, market(), f, floor=1000.0, days=1)
    # In hours 0 to 9, the pairs fit. In hours 10 to 23, the exposure is past the cap, so no pair opens. That is 14
    # hours, and each hour rejects two legs of 100.
    assert out["refused_hedged"] == pytest.approx(14 * 2 * 100.0, rel=1e-9)


@pytest.mark.parametrize(
    "accumulate,gap,churn_share,expected",
    # In hours 0 to 4, the clients accumulate and the churn is clipped to the cap. In hours 5 to 9, the exposure idles
    # at the cap. In hours 10 to 23, the exposure is past the cap and the churn is exempt. The gap of the short book
    # stays under the 200:1 close-out trigger.
    [("long", 0.10, 10.75, 7300.0), ("short", 0.002, 10.015, 5830.0)],
)
def test_a_shrinking_order_past_the_cap_is_not_refused(accumulate, gap, churn_share, expected):
    # Clients accumulate positions on one side until a gap at hour 10 takes |exposure| past the floor of 1,000. Churn
    # on the other side then arrives in orders larger than cap + |exposure|. The engine exempts every fill that moves
    # the exposure toward zero, including a fill that moves it across zero. The final acceptance stage therefore
    # accepts the churn in full and counts no rejection.
    long_side = accumulate == "long"
    b = bars(gap_at=10, gap=gap)
    f = flow(hold_h=24, long_share=1.0 if long_side else 0.0)
    f.classes = f.classes + [
        FlowClass(kind="directional", hold_h=0, bucket=0, margin_share=churn_share, mean_hold_h=1.0, mean_sqrt_hold_h=1.0, long_share=0.0 if long_side else 1.0)
    ]
    out = run(b, market(), f, floor=1000.0, days=1)
    assert out["refused"] == pytest.approx(expected, rel=1e-9)


def test_accepted_share_exempts_a_step_that_moves_the_exposure_toward_zero():
    cap = np.array([1000.0])
    # Past the cap, a netted step that moves the exposure toward zero, including across zero, is accepted in full on
    # both sides. A step that grows the exposure clips the crowded side to the cap.
    long_ok, short_ok = accounting.accepted_share(np.array([-1100.0]), cap, np.array([2150.0]), np.array([0.0]))
    assert long_ok == pytest.approx(1.0)
    assert short_ok == pytest.approx(1.0)
    long_ok, short_ok = accounting.accepted_share(np.array([1100.0]), cap, np.array([0.0]), np.array([2150.0]))
    assert long_ok == pytest.approx(1.0)
    assert short_ok == pytest.approx(1.0)
    long_ok, _ = accounting.accepted_share(np.array([-1100.0]), cap, np.array([3500.0]), np.array([0.0]))
    assert long_ok == pytest.approx(2100.0 / 3500.0)


def test_hedged_churn_pays_the_pair_fee_for_its_two_accounts():
    # Hedged churn is a pair in two accounts. Each account pays the profit fee on its own positive realised PnL. For
    # each pair, the expected fee is 0.1 * N * E[max(R,0) + max(-R,0)], which is 0.2 * N * gain for a symmetric
    # return R. That is 10% of both legs' expected gain. `pair_exit` charges the same amount after the fact, as
    # `profit_fee` in `crates/core/src/execution/validation.rs` does. The mint basis is the losing leg's loss, which
    # is N * E|R| = 2 * N * gain.
    moves = {h: (0.01, -0.01, 0.0) for h in range(prices.WEEK)}
    f = flow("hedged", hold_h=0, mean_hold_h=0.25)
    out = run(bars(hour_moves=moves), market(), f)
    sigma = 0.02 / np.sqrt(4 * np.log(2))
    gain = simulate.GAIN_PER_SD * sigma * np.sqrt(0.25)
    both_legs = 200.0  # The class's whole margin at 200:1, which is two legs of 100.
    expected = 0.1 * both_legs * gain * prices.WEEK
    assert out["fee"] == pytest.approx(expected, rel=1e-6)
    assert out["mint_basis"] == pytest.approx(both_legs * gain * prices.WEEK, rel=1e-6)
    assert out["deposits"] == pytest.approx(expected, rel=1e-6)  # Churners bring the cash that they pay.


def test_a_kind_missing_its_profiles_opens_nothing():
    # A kind has no rows in the size and leverage profiles when it had no weight in the derivation sample. Such a kind
    # opens nothing, and the simulation does not crash on the missing keys.
    f = flow("hedged")
    f.sizes = {key: value for key, value in f.sizes.items() if key[0] == "directional"}
    f.leverage = {key: value for key, value in f.leverage.items() if key[0] == "directional"}
    out = run(bars(), market(), f)
    assert out["deposits"] == 0.0
    assert out["nav_end"] == pytest.approx(0.0, abs=1e-9)


def test_churn_takes_no_reopening_gap():
    # Churn opens after the open. A market that reopens 1% up after a closure therefore moves only the positions held
    # through the closure, and churn has none.
    b = bars(gap_at=41, gap=0.01, closed=tuple(range(30, 41)))
    out = run(b, market(), flow(hold_h=0, mean_hold_h=0.5))
    assert out["nav_end"] == pytest.approx(0.0, abs=1e-9)


def test_a_currency_move_alone_leaves_churn_flat():
    out = run(bars(fx_gap_at=50, fx_gap=0.10), market(quoted_in_fx=True), flow(hold_h=0, mean_hold_h=0.5))
    assert out["nav_end"] == pytest.approx(0.0, abs=1e-9)


def test_churn_on_a_market_quoted_in_its_own_currency_converts_its_gain():
    # In USD-JPY, a long that gains 1% in yen inside the hour is worth 1% / 1.01 in USD at the close.
    moves = {50: (0.01, 0.0, np.log(1.01))}
    out = run(bars(hour_moves=moves), market(self_quoted=True), flow(hold_h=0, mean_hold_h=0.5))
    gain = 0.5 * 200 * 0.01 / 1.01
    assert out["nav_end"] == pytest.approx(-gain + out["fee"], rel=1e-4)
    assert out["nav_end"] < -0.9


def test_a_financing_credit_absorbs_part_of_a_loss_past_the_balance():
    # Shorts that are held for 4 hours are credited 0.02, which is 1 bp of 200, at the 22:00 rollover. A 1% rise at
    # hour 23 closes out the four open shorts, each of which is down 2 on a balance of 1. The three opened before the
    # rollover lose 0.98 past their balance, and the one opened at hour 22 loses 1.
    out = run(bars(gap_at=23, gap=0.01), market(fin=0.0, fin_short=-1e-4), flow(hold_h=4, long_share=0.0))
    assert out["bad_debt"] == pytest.approx(3 * 0.98 + 1.0, rel=1e-4)


def test_each_account_of_a_pair_pays_its_own_financing():
    # Pairs are held for 4 hours. Each leg has a notional of 100 and a balance of 0.5, and each pays 0.01 at the 22:00
    # rollover. A 1% fall at hour 23 closes the pairs. The long loses 1. For the three pairs that crossed the
    # rollover, its 0.01 of financing is written off together with the 0.5 past its balance.
    out = run(bars(gap_at=23, gap=-0.01), market(fin=1e-4), flow("hedged", hold_h=4))
    assert out["bad_debt"] == pytest.approx(3 * 0.51 + 0.5, rel=1e-4)


def test_the_farming_variants_scale_hedged_flow_alone():
    f = flow()
    f.classes = f.classes + [FlowClass(kind="hedged", hold_h=1, bucket=0, margin_share=1.0, mean_hold_h=1.0, mean_sqrt_hold_h=1.0, long_share=0.5)]
    base = run(bars(), market(), f)
    none = run(bars(), market(), f, hedged_scale=0.0)
    double = run(bars(), market(), f, hedged_scale=2.0)
    assert none["desired_directional"] == base["desired_directional"] == double["desired_directional"]
    hedged = base["desired"] - base["desired_directional"]
    assert none["desired"] - none["desired_directional"] == 0.0
    assert double["desired"] - double["desired_directional"] == pytest.approx(2 * hedged)


def test_spreads_are_house_income_on_a_flat_path():
    without = run(bars(), market(), flow())
    out = run(bars(), market(), flow(), spread_bps=(2.0,))
    assert without["spread_income"] == 0.0
    assert out["spread_income"] > 0.0
    assert out["nav_end"] == pytest.approx(out["spread_income"])
    assert float(out["identity_gap"]) < 1e-9


@pytest.mark.parametrize("spread_bps, gain", [(None, 2.0), ((2.0,), 2.0 - 2 * 2e-4 * 200)])
def test_a_winning_close_pays_the_schedules_fee_at_its_hold_on_its_gain_after_the_spread(spread_bps, gain):
    schedule = accounting.HoldFee(points=((3600.0, 0.5), (7200.0, 0.1)), interp="log")
    out = run(bars(gap_at=50, gap=0.01), market(), flow(), fee_schedule=schedule, spread_bps=spread_bps)
    # The hour-long hold pays the schedule's 50% on its gain of 2, against the standard fee of 0.2. With a spread, the
    # fee is on the gain of 2 less the 2 bps of both fills on the 200 of notional.
    assert out["fee"] == pytest.approx(0.5 * gain, rel=1e-4)


@pytest.mark.parametrize("f", [flow(), flow("hedged"), flow(hold_h=0, mean_hold_h=0.25), flow("hedged", hold_h=0, mean_hold_h=0.25)],
                         ids=["directional", "pair", "churn", "hedged churn"])
def test_every_fill_pays_the_spread_on_its_notional(f):
    # 200 of notional opens each hour, as one position or as a pair's two legs of 100. Each fill pays the spread at
    # its open and at its close.
    out = run(bars(), market(), f, spread_bps=(2.0,))
    assert out["spread_income"] == pytest.approx(2 * 2e-4 * 200 * prices.WEEK, rel=1e-9)
    assert out["nav_end"] == pytest.approx(out["spread_income"], rel=1e-9)
    assert float(out["identity_gap"]) < 1e-9


SCHEDULE = accounting.HoldFee(points=((60.0, 1.0), (7200.0, 0.1)), interp="log")


@pytest.mark.parametrize("spread_bps", [None, 2.0])
@pytest.mark.parametrize("kind, legs", [("directional", 1), ("hedged", 2)])
def test_churn_pays_the_schedules_fee_on_its_gain_after_the_spread(kind, legs, spread_bps):
    # This test follows the churn tests for the standard fee, but uses the schedule's fee for a quarter-hour hold.
    # Every hold of the class is a quarter hour, because the square of its mean square-root hold equals its mean
    # hold. Each account pays the fee on its own expected gain after both fills' spreads, which is
    # `sigma sqrt(h) psi(2 s / (sigma sqrt(h)))`. A pair's two accounts therefore pay it on both legs. With no
    # spread, the expected gain is `GAIN_PER_SD * sigma * sqrt(h)`.
    rate = float(accounting.fee_bps_at(SCHEDULE, 900.0)) / 1e4
    assert 0.1 < rate < 1.0
    moves = {h: (0.01, -0.01, 0.0) for h in range(prices.WEEK)}
    spread = (spread_bps,) if spread_bps else None
    out = run(bars(hour_moves=moves), market(), flow(kind, hold_h=0, mean_hold_h=0.25), fee_schedule=SCHEDULE, spread_bps=spread)
    sigma = 0.02 / np.sqrt(4 * np.log(2))
    s = (spread_bps or 0.0) / 1e4
    unit = sigma * np.sqrt(0.25) * float(holdfee.psi(2 * s / (sigma * np.sqrt(0.25))))
    notional = 200.0 if kind == "directional" else 100.0 * legs
    if not spread_bps:
        assert unit == pytest.approx(simulate.GAIN_PER_SD * sigma * np.sqrt(0.25))
    # The class's table interpolates between values of 2 s / sigma (`holdfee.V`).
    assert out["fee"] == pytest.approx(rate * unit * notional * prices.WEEK, rel=1e-4 if spread_bps else 1e-9)
    assert out["churn_fee"] == pytest.approx(out["fee"], rel=1e-9)
    assert out["deposits"] == pytest.approx(out["fee"] + out["spread_income"], rel=1e-6)
    assert float(out["identity_gap"]) < 1e-9


@pytest.mark.parametrize("spread_bps", [None, 2.0])
def test_a_pairs_winning_leg_pays_the_schedules_fee_at_its_hold(spread_bps):
    # This test repeats `test_a_pair_never_moves_exposure_and_gaps_cost_the_house` with a fee schedule and an hour's
    # hold. The short gains 1 and pays the schedule's fee for an hour on that gain, less both fills' spreads on its
    # notional of 100. The long's loss past its balance is bad debt either way.
    rate = float(accounting.fee_bps_at(SCHEDULE, 3600.0)) / 1e4
    assert 0.1 < rate < 1.0
    spread = (spread_bps,) if spread_bps else None
    out = run(bars(gap_at=50, gap=-0.01), market(), flow("hedged"), fee_schedule=SCHEDULE, spread_bps=spread)
    gain = 1.0 - 2 * (spread_bps or 0.0) / 1e4 * 100
    assert out["bad_debt"] == pytest.approx(0.5, rel=1e-4)
    assert out["fee"] == pytest.approx(rate * gain, rel=1e-4)
    assert out["nav_end"] == pytest.approx(rate * gain - 0.5 + out["spread_income"], rel=1e-4)


# A size profile with half of the margin in orders of 200 and half in orders of 2,000.
TWO_SIZES = (np.array([1.0, 199.9, 200.0, 1999.9, 2000.0]), np.array([0.0, 0.0, 0.5, 0.5, 1.0]))
# Spread bands of 2 bps up to 1,000 of notional and 6 bps above that.
TWO_BANDS = ((1000.0, 2.0), (None, 6.0))
# The cell of the large orders runs from 1,999.9 to 2,000. It pays the rate at its lower bound (`flow.spread_table`),
# which is (1,000 * 2 + 999.9 * 6) / 1,999.9 bps, a little under 4 bps.
LARGE_BPS = float(accounting.staircase_rate(1999.9, TWO_BANDS))


def test_the_orders_that_fit_pay_their_own_mean_spread():
    # Under a room of 1,000, only the orders of 200 fit, and all of them are in the first band. With a room past
    # 2,000, the orders of 2,000 fit too. They pay about (1,000 * 2 + 1,000 * 6) / 2,000 = 4 bps.
    f = flow()
    f.sizes = {key: TWO_SIZES for key in f.sizes}
    tables = {kind: [model_flow.spread_table(TWO_SIZES, TWO_BANDS)] for kind in simulate.KINDS}
    total_cap = np.full((1, 1), 1e12)
    small = simulate.order_fits(np.zeros((1, 1, 1)), np.full((1, 1, 1), 1000.0), total_cap, f, "capped", ["S"], tables)
    assert small["long"][0, 0, 0] == pytest.approx(0.5)
    assert small["long_rate"][0, 0, 0] == pytest.approx(2e-4)
    large = simulate.order_fits(np.zeros((1, 1, 1)), np.full((1, 1, 1), 5000.0), total_cap, f, "capped", ["S"], tables)
    assert large["long"][0, 0, 0] == pytest.approx(1.0)
    assert LARGE_BPS == pytest.approx(4.0, rel=1e-4)
    assert large["long_rate"][0, 0, 0] == pytest.approx((0.5 * 2 + 0.5 * LARGE_BPS) * 1e-4)
    nothing = simulate.order_fits(np.zeros((1, 1, 1)), np.zeros((1, 1, 1)), total_cap, f, "capped", ["S"], tables)
    assert nothing["long"][0, 0, 0] == nothing["long_rate"][0, 0, 0] == 0.0


@pytest.mark.parametrize("f", [flow(hold_h=0, mean_hold_h=0.25), flow("hedged", hold_h=0, mean_hold_h=0.25)], ids=["churn", "hedged churn"])
def test_one_band_prices_churn_as_its_spread(f):
    # A single band is a flat spread, and churn pays both fills within its hour. The income, the fees and the NAV are
    # therefore the same as with `spread_bps`.
    moves = {h: (0.01, -0.01, 0.0) for h in range(prices.WEEK)}
    flat = run(bars(hour_moves=moves), market(), f, spread_bps=(2.0,), fee_schedule=SCHEDULE)
    banded = run(bars(hour_moves=moves), market(), f, spread_bands=(((None, 2.0),),), fee_schedule=SCHEDULE)
    for key in ("spread_income", "fee", "nav_end", "deposits"):
        assert banded[key] == pytest.approx(flat[key], rel=1e-9)


@pytest.mark.parametrize("f", [flow(), flow("hedged")], ids=["directional", "pair"])
def test_with_size_bands_a_position_pays_its_closing_spread_at_its_exit(f):
    # Each hour opens 200 of notional that is held for an hour. `spread_bps` charges both fills at the open. With
    # bands, the closing fill pays at the exit. The position opened in the week's last hour settles past the
    # horizon, so it has paid only its opening spread.
    flat = run(bars(), market(), f, spread_bps=(2.0,))
    banded = run(bars(), market(), f, spread_bands=(((None, 2.0),),))
    last_close = 2e-4 * 200
    assert banded["spread_income"] == pytest.approx(flat["spread_income"] - last_close, rel=1e-9)
    assert banded["nav_end"] == pytest.approx(flat["nav_end"] - last_close, rel=1e-9)
    assert banded["nav_end"] == pytest.approx(banded["spread_income"], rel=1e-9)
    assert float(banded["identity_gap"]) < 1e-9


def test_a_position_past_its_balance_pays_no_closing_spread():
    # The long opened at hour 49 gaps 1% against it at hour 50's open. At 200:1, it loses 2 on a balance of 1, so it
    # leaves nothing to its client, and the house takes no closing spread from it.
    calm = run(bars(), market(), flow(), spread_bands=(((None, 2.0),),))
    gapped = run(bars(gap_at=50, gap=-0.01), market(), flow(), spread_bands=(((None, 2.0),),))
    assert gapped["bad_debt"] > 0
    assert gapped["spread_income"] == pytest.approx(calm["spread_income"] - 2e-4 * 200, rel=1e-9)
    assert float(gapped["identity_gap"]) < 1e-9


def test_with_size_bands_each_order_pays_its_own_bands():
    # Half of the margin is in orders of 200 of notional, and half is in orders of 2,000. Each hour has room for
    # both. The income is both fills of each order at its own staircase, which is 2 bps on the small orders and 4 bps
    # on the large orders. The exception is the closing fill of the last hour's position, which settles past the
    # horizon.
    f = flow()
    f.sizes = {key: TWO_SIZES for key in f.sizes}
    out = run(bars(), market(), f, spread_bands=(TWO_BANDS,))
    assert out["spread_income"] == pytest.approx((0.5 * 2e-4 + 0.5 * LARGE_BPS / 1e4) * 200 * (2 * prices.WEEK - 1), rel=1e-9)
    assert out["nav_end"] == pytest.approx(out["spread_income"], rel=1e-9)
    # Under a floor of 1,000, the large orders never fit, and the small orders pay the first band.
    small = run(bars(), market(), f, floor=1000.0, spread_bands=(TWO_BANDS,))
    assert small["filled"] == pytest.approx(0.5 * 200 * prices.WEEK, rel=1e-9)
    assert small["spread_income"] == pytest.approx(2e-4 * small["filled"] * (2 * prices.WEEK - 1) / prices.WEEK, rel=1e-9)


def test_a_scenario_prices_by_spread_bps_or_bands_not_both():
    with pytest.raises(ValueError):
        run(bars(), market(), flow(), spread_bps=(2.0,), spread_bands=(((None, 2.0),),))

import numpy as np
import pytest

from trigger import honest, paths
from trigger.paths import BINS_PER_HOUR

BTC_MARGIN = [{"up_to": "2000000", "bps": 100}, {"up_to": "10000000", "bps": 200}, {"bps": 500}]
BTC_SPREAD = [(2e6, 2e-4), (10e6, 4e-4), (np.inf, 8e-4)]


def flow(spread=BTC_SPREAD, classes=()):
    sizes = honest.Sizes(lo=np.array([1e5]), hi=np.array([1e6]), prob=np.array([1.0]))
    return honest.MarketFlow("BTC-USD", BTC_MARGIN, spread, tuple(classes), {"directional": sizes, "hedged": sizes})


def test_staircase_charges_each_slice_its_band():
    got = honest.staircase(np.array([1e6, 6e6, 20e6]), BTC_SPREAD)
    assert got == pytest.approx([2e-4, (400 + 1600) / 6e6, (400 + 3200 + 8000) / 20e6])
    assert honest.margin_for(np.array([1e6, 20e6]), BTC_MARGIN) == pytest.approx([1e4, 2e4 + 1.6e5 + 5e5])


def test_lognormal_hold_matches_the_class_moments():
    mu, sigma = honest.lognormal_hold(0.0766, 0.19719)
    h = np.exp(np.random.default_rng(1).normal(mu, sigma, 2_000_000))
    assert h.mean() / 3600 == pytest.approx(0.0766, rel=0.03)
    assert np.sqrt(h / 3600).mean() == pytest.approx(0.19719, rel=0.01)


def test_count_sizes_weighs_each_bin_by_margin_share_over_margin():
    bounds = np.array([1.0, 1e6, 2e7])
    s = honest.count_sizes(bounds, np.array([0.0, 0.5, 1.0]), BTC_MARGIN)
    per_margin = 0.5 / honest.margin_for(np.sqrt(bounds[:-1] * bounds[1:]), BTC_MARGIN)
    assert s.prob == pytest.approx(per_margin / per_margin.sum())
    assert s.draw(np.random.default_rng(2), 1000).max() <= 2e7


def one_position(x, side, hold_bins, notional=1e6, fee=0.1, opened=0):
    p = paths.from_array(np.asarray(x, dtype=float))
    out = honest.settle(p, paths.Crossings(p), np.array([opened]), np.array([hold_bins]), np.array([notional]), np.array([float(side)]),
                        flow(), np.array([100.0]), lambda h: np.full(np.shape(h), fee), paths.next_open(p.is_open))
    return [v[0] for v in out]


def test_a_winning_close_pays_both_spreads_and_the_fee():
    x = np.zeros(BINS_PER_HOUR)
    x[5:] = np.log(1.01)
    _, closed, _, client, loss, bad = one_position(x, 1, 10)
    assert closed == 10 and client == 1e6
    assert loss == pytest.approx((1e6 * 0.01 - 2 * 2e-4 * 1e6) * 0.9)
    assert bad == 0.0


def test_a_close_out_loses_at_most_the_balance_and_the_rest_is_bad_debt():
    x = np.zeros(BINS_PER_HOUR)
    x[5:] = np.log(1 - 0.02)  # The gap is past the whole margin of 1%.
    _, closed, _, _, loss, bad = one_position(x, 1, 100)
    assert closed == 5
    assert loss == pytest.approx(-1e4)  # The house collects the balance, and a loss pays no fee.
    assert bad == pytest.approx(1e6 * 0.02 + 400 - 1e4)


def test_a_close_out_fires_at_half_the_margin_less_the_opening_spread():
    adverse = 0.5 * 1e4 / 1e6 - 2e-4
    x = np.zeros(BINS_PER_HOUR)
    x[3] = np.log(1 - adverse * 0.99)
    x[4:] = np.log(1 - adverse * 1.01)
    _, closed, *_ = one_position(x, 1, 100)
    assert closed == 4
    _, closed, *_ = one_position(-x, -1, 100)  # This is the mirror image for a short.
    assert closed == 4


def test_a_pair_ends_when_either_leg_is_closed_out():
    x = np.zeros(BINS_PER_HOUR)
    x[7:] = np.log(1 - 0.02)
    p = paths.from_array(x)
    closed, long_leg, short_leg, bad = honest.settle_pairs(p, paths.Crossings(p), np.array([0]), np.array([100]), np.array([1e6]),
                                                           flow(), np.array([100.0]), lambda h: np.full(np.shape(h), 0.1),
                                                           paths.next_open(p.is_open))
    assert closed[0] == 7
    assert long_leg[0] == pytest.approx(-1e4)
    assert short_leg[0] == pytest.approx((1e6 * 0.02 - 400) * 0.9)
    assert bad[0] == pytest.approx(1e6 * 0.02 + 400 - 1e4)


def test_a_close_planned_in_a_closed_spell_waits_for_the_open():
    x = np.zeros(2 * BINS_PER_HOUR)
    is_open = np.ones(2 * BINS_PER_HOUR, dtype=bool)
    is_open[50:BINS_PER_HOUR] = False
    p = paths.from_array(x, is_open)
    out = honest.settle(p, paths.Crossings(p), np.array([0]), np.array([60]), np.array([1e6]), np.array([1.0]), flow(),
                        np.array([100.0]), lambda h: np.full(np.shape(h), 0.1), paths.next_open(p.is_open))
    assert out[1][0] == BINS_PER_HOUR


def test_on_a_flat_path_the_house_collects_every_spread_and_marks_nothing():
    hours = 48
    x = np.zeros(hours * BINS_PER_HOUR)
    p = paths.from_array(x)
    classes = [honest.FlowClass("directional", 2000.0, np.log(600.0), 0.5, 1.0, 3600.0, 0.5, 100.0),
               honest.FlowClass("hedged", 1000.0, np.log(9000.0), 0.3, 3600.0, np.inf, 0.5, 100.0)]
    mf = flow(spread=[(np.inf, 3e-4)], classes=classes)
    out = honest.simulate(p, mf, np.zeros(hours), lambda h: np.full(np.shape(h), 0.1), np.random.default_rng(3))
    assert out.gross.sum() == 0.0 and out.bad.sum() == 0.0
    assert np.allclose(out.marked(x), out.net)
    # Every leg pays 3 basis points on each fill. The notional settled is therefore the house's take divided by 6 basis
    # points. It equals the classes' rate of opening notional over the hours in which positions had time to close.
    settled = -out.net.sum() / 6e-4
    assert settled == pytest.approx(3000.0 * hours * 3600, rel=0.08)
    assert np.cumsum(out.exposure)[-1] == pytest.approx(0.0, abs=1e-3)


def discounted_flow(discount):
    """Returns BTC-USD's flow with accounts that post `discount` less margin, and with close-outs on the market's own bands."""
    sizes = honest.Sizes(lo=np.array([1e5]), hi=np.array([1e6]), prob=np.array([1.0]))
    bands = [{**t, "bps": t["bps"] * (1 - discount)} for t in BTC_MARGIN]
    return honest.MarketFlow("BTC-USD", bands, BTC_SPREAD, (), {"directional": sizes, "hedged": sizes}, closeout_tiers=BTC_MARGIN)


def test_a_discounted_account_is_closed_out_nearer_its_balance_than_half_of_it():
    # A $1M position on bands 30% under the market's bands posts $7,000. The close-out level is half of the market's $10,000.
    mf = discounted_flow(0.3)
    balance = honest.margin_for(np.array([1e6]), mf.margin_tiers)
    assert balance == pytest.approx([7e3])
    assert honest.closeout_buffer(balance, np.array([1e6]), mf) == pytest.approx([(7e3 - 5e3) / 1e6])
    assert honest.closeout_buffer(balance, np.array([1e6]), flow()) == pytest.approx([0.5 * 7e3 / 1e6])  # Without the market's bands, the level is half of the balance.
    x = np.zeros(BINS_PER_HOUR)
    adverse = 2e3 / 1e6 - 2e-4
    x[3] = np.log(1 - adverse * 0.99)
    x[4:] = np.log(1 - adverse * 1.01)
    p = paths.from_array(x)
    out = honest.settle(p, paths.Crossings(p), np.array([0]), np.array([100]), np.array([1e6]), np.array([1.0]), mf, np.array([1e4 / 70.0]),
                        lambda h: np.full(np.shape(h), 0.1), paths.next_open(p.is_open))
    assert out[1][0] == 4


def test_the_same_move_closes_out_a_discounted_account_and_not_the_undiscounted_one():
    x = np.zeros(BINS_PER_HOUR)
    x[5:] = np.log(1 - 0.0045)  # The move of 0.45% is past the discounted account's buffer of 0.2%, and the account's close-out level is 0.5% of the notional. The move is short of the full account's buffer of 0.48%.
    p = paths.from_array(x)

    def closed(mf, leverage):
        return honest.settle(p, paths.Crossings(p), np.array([0]), np.array([100]), np.array([1e6]), np.array([1.0]), mf, np.array([leverage]),
                             lambda h: np.full(np.shape(h), 0.1), paths.next_open(p.is_open))[1][0]

    assert closed(flow(), 100.0) == 100  # With the full bands, the buffer is 0.48% and the move is 0.45%.
    assert closed(discounted_flow(0.3), 1e4 / 70.0) == 5


def excess_flow(own_bands: bool):
    """Returns BTC-USD's flow at no discount. It is closed out on the market's bands when `own_bands` is true, and at half the balance otherwise, which is the study's default run."""
    sizes = honest.Sizes(lo=np.array([1e5]), hi=np.array([1e6]), prob=np.array([1.0]))
    return honest.MarketFlow("BTC-USD", BTC_MARGIN, BTC_SPREAD, (), {"directional": sizes, "hedged": sizes},
                             closeout_tiers=BTC_MARGIN if own_bands else None)


def test_collateral_above_the_requirement_is_closed_out_at_half_the_requirement_when_a_run_sets_a_discount_even_of_zero():
    # A position of $1M at 25x posts $40k against a requirement of $10k. The account is closed out after a move of 3.5% less the spread, and not after a move of 2%.
    balance = np.array([4e4])
    assert honest.closeout_buffer(balance, np.array([1e6]), excess_flow(True)) == pytest.approx([0.035])
    assert honest.closeout_buffer(balance, np.array([1e6]), excess_flow(False)) == pytest.approx([0.02])

    def closed(mf, side, move):
        x = np.zeros(BINS_PER_HOUR)
        x[5:] = np.log1p(move)
        p = paths.from_array(x)
        out = honest.settle(p, paths.Crossings(p), np.array([0]), np.array([100]), np.array([1e6]), np.array([float(side)]), mf, np.array([25.0]),
                            lambda h: np.full(np.shape(h), 0.1), paths.next_open(p.is_open))
        return out[1][0]

    for side in (1, -1):  # A long falls and a short rises. The move is past the default's 2% and short of the market's 3.5%.
        assert closed(excess_flow(False), side, -0.028 * side) == 5
        assert closed(excess_flow(True), side, -0.028 * side) == 100
        assert closed(excess_flow(True), side, -0.04 * side) == 5


def test_a_pair_on_excess_collateral_ends_when_either_leg_passes_the_buffer_its_rule_sets():
    def ended(mf, move):
        x = np.zeros(BINS_PER_HOUR)
        x[5:] = np.log1p(move)
        p = paths.from_array(x)
        closed, *_ = honest.settle_pairs(p, paths.Crossings(p), np.array([0]), np.array([100]), np.array([1e6]), mf, np.array([25.0]),
                                         lambda h: np.full(np.shape(h), 0.1), paths.next_open(p.is_open))
        return closed[0]

    for move in (-0.028, 0.028):  # Either leg ends the pair. The long ends it on a fall, and the short ends it on a rise.
        assert ended(excess_flow(False), move) == 5
        assert ended(excess_flow(True), move) == 100
    assert ended(excess_flow(True), -0.04) == 5 and ended(excess_flow(True), 0.04) == 5

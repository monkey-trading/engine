"""This module tests the launch pricing bundle of each volume tier against hand-worked cases from the genesis."""

import numpy as np
import pytest

from caps import pricing
from caps.common import genesis, use

use("cap")

BTC = next(m for m in genesis()["markets"] if m["symbol"] == "BTC-USD")


@pytest.mark.parametrize("tier, bands", [
    (0, ((5e5, 2.0), (1e7, 4.0), (None, 8.0))),  # A quarter of the first bound of $2M.
    (1, ((1e6, 2.0), (1e7, 4.0), (None, 8.0))),
    (2, ((2e6, 2.0), (1e7, 4.0), (None, 8.0))),
    (3, ((5e6, 2.0), (1e7, 4.0), (None, 8.0))),  # Two and a half times the first bound, which is under the second bound.
])
def test_a_tier_moves_the_first_spread_bound_and_no_rate(tier, bands):
    assert pricing.spread_bands(BTC, tier) == bands


def test_the_first_band_ends_at_most_at_the_second_bound():
    spec = {"spread_tiers": [{"up_to": "2000000", "tenth_bps": 20}, {"up_to": "3000000", "tenth_bps": 40}, {"tenth_bps": 80}]}
    assert pricing.spread_bands(spec, 3) == ((3e6, 2.0), (None, 8.0))


def test_tenths_of_a_bp_price_fx_below_one_bp():
    eur = next(m for m in genesis()["markets"] if m["symbol"] == "EUR-USD")
    assert pricing.spread_bands(eur, 2)[0] == (1e7, 0.4)


@pytest.mark.parametrize("tier, hold_s, fee", [(0, 5.0, 1.0), (0, 10.0, 1.0), (0, 900.0, 0.10), (2, 3600.0, 0.09), (3, 900.0, 0.08)])
def test_the_fee_holds_the_full_fee_to_10s_and_the_discounted_base_from_15_minutes(tier, hold_s, fee):
    schedule = pricing.fee_schedule(tier, genesis()["params"])
    assert float(schedule.bps(hold_s)) / 1e4 == pytest.approx(fee)
    # Just short of 15 minutes, every tier still pays the curve, which is at or above the base.
    assert float(schedule.bps(899.0)) / 1e4 >= 0.10


def test_the_fee_falls_with_the_hold_between_its_points():
    schedule = pricing.fee_schedule(0, genesis()["params"])
    holds = np.geomspace(1.0, 3600.0, 400)
    fees = schedule.bps(holds)
    assert (np.diff(fees) <= 0).all()
    assert 0.10 < float(schedule.bps(60.0)) / 1e4 < 1.0


@pytest.mark.parametrize("tiers, floor, out", [
    (BTC["margin_tiers"], 500, [{"bps": 500}]),  # The floor gives 20x where BTC-USD allows 100x.
    (BTC["margin_tiers"], 200, [{"up_to": "10000000", "bps": 200}, {"bps": 500}]),
    ([{"up_to": "500000", "bps": 1000}, {"bps": 2000}], 500, [{"up_to": "500000", "bps": 1000}, {"bps": 2000}]),  # A band of 10x is unchanged by the floor.
])
def test_a_tiers_floor_raises_the_initial_bands(tiers, floor, out):
    assert pricing.initial_bands(tiers, floor) == out


def test_no_genesis_band_reaches_its_close_spread_ceiling_at_level_0():
    widest = pricing.check_ceilings(genesis())
    assert widest["BTC-USD"] == (8.0, 30)
    bad = genesis()
    bad["close_spread_ceilings"] = [dict(c, max_close_spread_bps=8) if c["market"] == BTC["id"] else c for c in bad["close_spread_ceilings"]]
    with pytest.raises(ValueError):
        pricing.check_ceilings(bad)


@pytest.mark.parametrize("leverage", [np.full(10, 50.0), np.full(10, 12.0), np.array([5.0, 15.0, 25.0, 45.0]), np.array([2.0, 30.0])])
def test_the_straddling_bins_leverage_lies_within_its_bounds(leverage):
    # Let g(c) be E[min(L, c)] for a bin that runs up to 50x. The bin's value at 10x and its mean are known. The
    # estimate is the midpoint of limits that contain the true value. It is exact when every position sits at the top
    # of the bin.
    truth = np.minimum(leverage, 20.0).mean()
    source, mean = np.minimum(leverage, 10.0).mean(), leverage.mean()
    est = pricing.straddling_leverage(source, 10.0, 20.0, 50.0, mean)
    lower = source + (mean - source) * 10 / 40
    upper = min(2 * source, mean, 20.0)
    assert lower - 1e-12 <= truth <= upper + 1e-12
    assert est == pytest.approx((lower + upper) / 2)
    if (leverage == 50).all():
        assert est == pytest.approx(20.0)


def test_a_flat_schedule_caps_each_bins_leverage_and_scales_its_sizes():
    from model.flow import Flow, FlowClass

    source = [{"up_to": "1000000", "bps": 1000}, {"bps": 2000}]
    src = "1000@1000000,2000"
    bounds, shares = np.array([1e3, 1e5, 1e6, 2e6]), np.array([0.2, 0.6, 0.9, 1.0])
    flow = Flow(classes=[FlowClass(k, 1, b, 1 / 6, 1.0, 1.0, 0.5) for k in ("directional", "hedged") for b in range(3)],
                leverage={(k, "capped", src): np.array([8.0, 10.0, 10.0]) for k in ("directional", "hedged")},
                daily_margin=np.array([1.0]), sizes={(k, "capped", src): (bounds, shares) for k in ("directional", "hedged")},
                long_share_ar1=0.0, long_share_resid_sd=0.0, long_share_slope=0.0)
    means = {(k, label): mean for k in ("directional", "hedged") for label, mean in (("1-50", 28.0), ("51-300", 160.0), ("301-1000", 570.0))}
    out = pricing.with_flat_schedule(flow, 500, source, means, ["1-50", "51-300", "301-1000"])
    lev = out.leverage[("directional", "capped", "500")]
    assert lev[1] == lev[2] == 20.0
    assert lev[0] == pytest.approx(pricing.straddling_leverage(8.0, 10.0, 20.0, 50.0, 28.0))
    scale = (lev.sum()) / 28.0
    new_bounds, new_shares = out.sizes[("directional", "capped", "500")]
    assert new_bounds[:3] == pytest.approx(bounds[:3] * scale)
    # Past the $1M limit of the 10x schedule, an order's margin is what bought the notional there, which is 100k + 1M * 20%.
    assert new_bounds[3] == pytest.approx(20 * (1e5 + 1e6 * 0.2))
    assert (new_shares == shares).all()


def test_a_discount_takes_a_share_off_every_band_and_keeps_the_bounds():
    assert pricing.discounted_bands(BTC["margin_tiers"], 0.1) == [{"bps": 90, "up_to": "2000000"}, {"bps": 180, "up_to": "10000000"}, {"bps": 450}]
    assert pricing.discounted_bands([{"bps": 50, "up_to": "5000000"}, {"bps": 300}], 0.3) == [{"bps": 35, "up_to": "5000000"}, {"bps": 210}]
    assert pricing.discounted_bands([{"bps": 25}], 0.3) == [{"bps": 17.5}]


def test_the_discount_design_has_tier_0_at_the_markets_bands_and_a_discount_on_the_higher_tiers():
    try:
        pricing.use_design("discount")
        assert [pricing.TIERS[t].margin_floor_bps for t in range(4)] == [0, 0, 0, 0]
        assert [pricing.TIERS[t].margin_discount for t in range(4)] == [0.0, 0.1, 0.2, 0.3]
        pricing.use_design("discount", {2: 0.25})
        assert pricing.TIERS[2].margin_discount == 0.25 and pricing.TIERS[1].margin_discount == 0.1
        pricing.use_design("launch")
        assert [pricing.TIERS[t].margin_floor_bps for t in range(4)] == [500, 200, 0, 0] and not any(pricing.TIERS[t].margin_discount for t in range(4))
    finally:
        pricing.use_design("launch")


def test_a_discount_raises_each_bins_leverage_towards_the_new_maximum_and_moves_the_sizes_by_what_the_margin_buys():
    from model.flow import Flow, FlowClass

    source = [{"up_to": "1000000", "bps": 1000}, {"bps": 2000}]
    bands = pricing.discounted_bands(source, 0.2)  # The bands are 8%, then 16%. The first band allows 12.5x.
    src, key = "1000@1000000,2000", "800@1000000,1600"
    bounds, shares = np.array([1e3, 1e5, 1e6, 2e6]), np.array([0.2, 0.6, 0.9, 1.0])
    flow = Flow(classes=[FlowClass(k, 1, b, 1 / 6, 1.0, 1.0, 0.5) for k in ("directional", "hedged") for b in range(3)],
                leverage={(k, "capped", src): np.array([8.0, 10.0, 10.0]) for k in ("directional", "hedged")},
                daily_margin=np.array([1.0]), sizes={(k, "capped", src): (bounds, shares) for k in ("directional", "hedged")},
                long_share_ar1=0.0, long_share_resid_sd=0.0, long_share_slope=0.0)
    means = {(k, label): mean for k in ("directional", "hedged") for label, mean in (("1-9", 5.0), ("10-50", 28.0), ("51-300", 160.0))}
    out = pricing.with_discount(flow, source, bands, means, ["1-9", "10-50", "51-300"])
    lev = out.leverage[("directional", "capped", key)]
    assert lev[0] == 8.0  # The bin is under the old maximum, so it is unchanged.
    assert lev[2] == 12.5  # Every position in the bin is above the new maximum.
    assert lev[1] == pytest.approx(pricing.straddling_leverage(10.0, 10.0, 12.5, 50.0, 28.0))
    new_bounds, new_shares = out.sizes[("directional", "capped", key)]
    scale = lev.sum() / np.array([8.0, 10.0, 10.0]).sum()  # The classes' margins are equal, so this is the change in notional per unit of margin across the kind.
    assert new_bounds[:3] == pytest.approx(bounds[:3] * scale) and scale > 1
    # The margin that bought $2M on the old bands (1M * 10% + 1M * 20%) buys $2.375M on the new bands, which is 18.75% more. That is $1M at 8% and then $1.375M at 16%.
    assert new_bounds[3] == pytest.approx(1e6 + (1e5 + 1e6 * 0.2 - 1e6 * 0.08) / 0.16)
    assert (new_shares == shares).all()
    assert pricing.with_discount(out, source, bands, means, ["1-9", "10-50", "51-300"]) is out  # The profiles are not built a second time.


def test_a_bin_that_bought_less_than_its_maximum_because_of_higher_bands_gains_at_most_the_discounts_factor():
    from model.flow import Flow, FlowClass

    source = [{"up_to": "1000000", "bps": 1000}, {"bps": 2000}]
    bands = pricing.discounted_bands(source, 0.2)
    src, key = "1000@1000000,2000", "800@1000000,1600"
    bounds, shares = np.array([1e3, 1e5, 1e6, 2e6]), np.array([0.2, 0.6, 0.9, 1.0])
    # The bins are 1-9, 10-12, 11-50 and 51-300. The top of bin 10-12 is between the old maximum of 10 and the new maximum of 12.5. Bin 11-50 straddles the new maximum. The last two bins buy less than 10 on the source.
    flow = Flow(classes=[FlowClass(k, 1, b, 1 / 8, 1.0, 1.0, 0.5) for k in ("directional", "hedged") for b in range(4)],
                leverage={(k, "capped", src): np.array([8.0, 9.9, 9.0, 9.0]) for k in ("directional", "hedged")},
                daily_margin=np.array([1.0]), sizes={(k, "capped", src): (bounds, shares) for k in ("directional", "hedged")},
                long_share_ar1=0.0, long_share_resid_sd=0.0, long_share_slope=0.0)
    labels = ["1-9", "10-12", "11-50", "51-300"]
    means = {(k, label): mean for k in ("directional", "hedged") for label, mean in zip(labels, (5.0, 11.0, 28.0, 160.0))}
    lev = pricing.with_discount(flow, source, bands, means, labels).leverage[("directional", "capped", key)]
    assert lev[0] == 8.0  # The bin is under the old maximum.
    assert lev[1] == pytest.approx(11.0)  # Every position in the bin is under the new maximum, so it buys its mean. That is within 1.25 times 9.9.
    assert lev[2] == pytest.approx(min(pricing.straddling_leverage(9.0, 10.0, 12.5, 50.0, 28.0), 9.0 * 1.25))  # The result is the midpoint of the chord, and it is within the limit.
    assert lev[3] == pytest.approx(9.0 * 1.25)  # The new maximum of 12.5 would give more than the margin can buy.
    assert (lev <= np.array([8.0, 9.9, 9.0, 9.0]) * 1.25 + 1e-9).all()


def test_with_tier_keys_each_market_by_its_discounted_bands_and_builds_their_profiles():
    from dataclasses import dataclass

    from model.flow import Flow, FlowClass, schedule_key

    @dataclass(frozen=True)
    class Markets:
        symbols: list
        schedule: list

    source = [{"up_to": "1000000", "bps": 1000}, {"bps": 2000}]
    other = [{"bps": 500}]
    specs = [{"symbol": "A", "margin_tiers": source}, {"symbol": "B", "margin_tiers": other}]
    src = schedule_key(source)
    bounds, shares = np.array([1e3, 1e5, 1e6, 2e6]), np.array([0.2, 0.6, 0.9, 1.0])
    flow = Flow(classes=[FlowClass(k, 1, b, 1 / 6, 1.0, 1.0, 0.5) for k in ("directional", "hedged") for b in range(3)],
                leverage={(k, "capped", s): np.array([8.0, 10.0, 10.0]) for k in ("directional", "hedged") for s in (src, schedule_key(other))},
                daily_margin=np.array([1.0]), sizes={(k, "capped", s): (bounds, shares) for k in ("directional", "hedged") for s in (src, schedule_key(other))},
                long_share_ar1=0.0, long_share_resid_sd=0.0, long_share_slope=0.0)
    means = {(k, label): mean for k in ("directional", "hedged") for label, mean in (("1-9", 5.0), ("10-50", 28.0), ("51-300", 160.0))}
    labels = ["1-9", "10-50", "51-300"]
    markets = Markets(["A", "B"], [src, schedule_key(other)])
    try:
        pricing.use_design("discount", {1: 0.2})
        new_markets, new_flow = pricing.with_tier(markets, flow, specs, 1, means, labels)
        assert new_markets.schedule == [schedule_key(pricing.discounted_bands(s["margin_tiers"], 0.2)) for s in specs]
        assert all(("directional", "capped", k) in new_flow.sizes for k in new_markets.schedule)
        same_markets, same_flow = pricing.with_tier(markets, flow, specs, 0, means, labels)  # Tier 0 uses the markets' own bands.
        assert same_markets is markets and same_flow is flow
    finally:
        pricing.use_design("launch")

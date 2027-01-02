"""These tests check the `binhouse` stage, which sizes the payout caps of the binary book.

They run the stage on small books of their own. They check the loss at the caps, the choice of ratio, the safe caps
and the rules of a currency. They also check the order book sweeps and the window tables of `opts.stage_window`,
which the binary stages use.
"""

import gzip

import numpy as np
import pytest

from opts import binhouse as H
from opts import stage_binhouse as SB
from opts import stage_window as SW
from test_binhouse import market, rules


@pytest.fixture(scope="module")
def book():
    """Returns two markets' books over the same windows, as a dict keyed by `(market, kind)`."""
    day = market(n=24 * 1500, vol=50.0, seed=3)
    u = np.random.default_rng(5).choice(day.starts(), 2000)
    rng = np.random.default_rng(6)
    out = {}
    for cur in ("BTC", "ETH"):
        eps = rng.standard_normal((len(u), H.SETTLE_NOISE_SLOTS))
        for k in H.KINDS:
            out[(cur, k)] = H.run_kind(day, u, k, rules(spread=0.02), H.Mix(longshot=0.0), rng, np.full(len(u), 0.5), eps)
    return out


def test_loss_of_both_markets_at_the_quantile_meets_the_budget(book):
    t = SB.size(book, 1.0, budget=0.05, quantile=0.999)
    assert t["loss_q"]["q99.9"] == pytest.approx(0.05)
    assert all(cs > 0 and ce == pytest.approx(cs * 1.0) for cs, ce in t["caps"].values())
    assert set(t["caps"]) == set(book) and len(t["caps"]) == 6
    # The markets together lose more than either alone at the same caps.
    assert all(q["q99.9"] < 0.05 for q in t["loss_q_by_market"].values())


def test_caps_scale_linearly_with_the_budget_and_keep_the_ratio(book):
    a, b = SB.size(book, 2.0, budget=0.025), SB.size(book, 2.0, budget=0.05)
    for key in book:
        assert b["caps"][key][0] == pytest.approx(2 * a["caps"][key][0])
        assert b["caps"][key][1] == pytest.approx(2 * b["caps"][key][0])
    assert b["capacity_gross_per_day"] == pytest.approx(2 * a["capacity_gross_per_day"])


def test_each_key_alone_loses_the_same_at_the_quantile_before_the_joint_scaling(book):
    # Each key's loss at the quantile starts as an equal share of the budget. One joint scaling leaves the losses equal.
    alone = list(SB.size(book, 2.0)["loss_q99.9_by_key"].values())
    assert max(alone) == pytest.approx(min(alone), rel=1e-6)


def test_chosen_ratio_is_the_tightest_whose_strike_cap_binds_in_a_tenth_of_series_at_most(book):
    best, table = SB.choose_ratio(book)
    assert [t["ratio"] for t in table] == list(SB.RATIOS)
    ok = [t["ratio"] for t in table if all(1.0 - b <= SB.STRIKE_BINDS_MAX for b in t["expiry_cap_binds"].values())]
    assert best["ratio"] == max(ok) if ok else best["ratio"] == min(SB.RATIOS)
    tighter = [t for t in table if t["ratio"] > best["ratio"]]
    assert all(any(1.0 - b > SB.STRIKE_BINDS_MAX for b in t["expiry_cap_binds"].values()) for t in tighter)


def test_a_looser_expiry_cap_lets_the_strike_cap_bind_more_often(book):
    tight, loose = SB.size(book, 0.25), SB.size(book, 4.0)
    assert loose["expiry_cap_binds"][("BTC", "daily")] < tight["expiry_cap_binds"][("BTC", "daily")]


def test_safe_caps_take_the_smallest_expiry_cap_of_the_flows_and_the_strike_cap_that_goes_with_it():
    flows = [{("BTC", "hourly"): (0.02, 0.01), ("ETH", "hourly"): (0.03, 0.02)}, {("BTC", "hourly"): (0.01, 0.005), ("ETH", "hourly"): (0.05, 0.03)}]
    got = SB.safe_caps(flows, 0.5)
    assert got[("BTC", "hourly")] == (0.01, 0.005) and got[("ETH", "hourly")] == (0.04, 0.02)


def test_books_snapshot_sweep_costs_by_venue(tmp_path, monkeypatch):
    monkeypatch.setattr(SW.W, "RAW", tmp_path)
    for venue, scale in (("coinbase", 1.0), ("kraken", 2.0)):
        d = tmp_path / "depth" / venue / "BTC-USD"
        d.mkdir(parents=True)
        for i, depth in enumerate((1.0, 0.5)):
            with gzip.open(d / f"2026120{i + 1}T000000.csv.gz", "wt") as fh:
                fh.write("side,price,size\n")
                fh.write(f"b,99.9,{depth * scale}\na,100.1,{depth * scale}\nb,99.0,10\na,101.0,10\n")
    rows = SW.run_books("BTC")
    r = [x for x in rows if x["venue"] == "kraken" and x["depth_bps"] == 20][0]
    assert r["snapshots"] == 2
    assert r["notional_min"] == pytest.approx(0.5 * 2.0 * 99.9) and r["notional_median"] > r["notional_min"]
    assert r["sweep_cost_min"] == pytest.approx(2 * 0.1 * 1.0)
    assert len(rows) == 2 * len(SW.SWEEP_BPS)


def test_window_tables_on_a_random_walk_grow_with_the_window(monkeypatch):
    n = 60 * 24 * 45
    rng = np.random.default_rng(11)
    # The series starts on a Sunday, in whole minutes.
    ts = 3 * 86_400 + 60 * np.arange(n, dtype=np.int64)
    close = 100.0 * np.exp(np.cumsum(rng.normal(0.0, 0.0004, n)))
    hi, lo = close * 1.0003, close * 0.9997
    monkeypatch.setattr(SW.io, "index_minutes", lambda sym: (ts, hi, lo, close))
    gap, flip, wick = SW.run_prices("BTC")
    h = [r for r in gap if r["kind"] == "hourly"]
    assert [r["window_min"] for r in h] == [1, 2, 5, 10, 15, 30]
    # A one-minute window is the last print.
    assert h[0]["gap_max"] == pytest.approx(0.0, abs=1e-9)
    assert all(a["gap_q99"] <= b["gap_q99"] for a, b in zip(h[:-1], h[1:]))
    assert all(a["bad_minute_shift_q99.99"] > b["bad_minute_shift_q99.99"] for a, b in zip(h[:-1], h[1:]))
    f = [r["flip_mean"] for r in flip if r["kind"] == "hourly"]
    assert f == sorted(f) and f[-1] > 0.03
    assert wick["minute_range"]["max"] == pytest.approx(0.0006, rel=0.01)
    # 45 days hold too few Fridays for the weekly table.
    assert {r["kind"] for r in gap} == {"hourly", "daily"}


def test_the_house_day_takes_the_proposals_grids_at_the_reference_price(tmp_path, monkeypatch):
    monkeypatch.setattr(SB, "RESULTS", tmp_path)
    tables = {"tail_floors.csv": [{"currency": "BTC", "horizon": "daily", "k": 1.0, "floor_up": 0.1, "floor_down": 0.9}],
              "ladder.csv": [{"currency": "BTC", "kind": "weekly", "alpha": 0.5, "half_width_sd": 2.5, "step_usd": s} for s in (2000.0, 3000.0, 5000.0)]}
    monkeypatch.setattr(SB, "read_csv", lambda path: tables[path.name])
    kinds = {k: {"alpha": 0.5, "half_width_sd": 2.5, "window_min": 30, "cutoff_min": 45, "base_spread": 0.035, "max_spread": 0.2}
             for k in H.KINDS}
    short = {"ratios": {k: 0.7 for k in H.KINDS}, "hour_profile": [1.0] * 24}
    rl = SB.rules_for("BTC", {"BTC": {"kinds": kinds}}, short, 80_000.0)
    # The grid has the widest weekly step, and half a daily rung of shift.
    assert rl.grid == H.Grid(spot_usd=80_000.0, phase_usd=5000.0, weekly_shift=0.5)
    # With no price, there is no grid.
    assert SB.rules_for("BTC", {"BTC": {"kinds": kinds}}, short).grid is None

import gzip

import numpy as np
import pytest

from opts import binhouse as H
from opts import stage_binhouse as SB
from opts import stage_window as SW
from test_binhouse import market, results, rules


@pytest.fixture(scope="module")
def book():
    day = market(vol=50.0, seed=3)
    _, res = results(day, rules(spread=0.02), paths=3000, seed=5)
    return res


def test_loss_at_the_quantile_meets_the_budget(book):
    t = SB.size(book, 1.0, budget=0.05, quantile=0.999)
    assert t["loss_q"]["q99.9"] == pytest.approx(0.05)
    assert all(cs > 0 and ce == pytest.approx(cs * 1.0) for cs, ce in t["caps"].values())


def test_caps_scale_linearly_with_the_budget_and_keep_the_ratio(book):
    a, b = SB.size(book, 2.0, budget=0.025), SB.size(book, 2.0, budget=0.05)
    for k in H.KINDS:
        assert b["caps"][k][0] == pytest.approx(2 * a["caps"][k][0])
        assert b["caps"][k][1] == pytest.approx(2 * b["caps"][k][0])
    assert b["capacity_gross_per_day"] == pytest.approx(2 * a["capacity_gross_per_day"])


def test_each_kind_alone_loses_the_same_at_the_quantile(book):
    t = SB.size(book, 1.0)
    losses = list(t["by_kind_loss_q99.9"].values())
    assert max(losses) == pytest.approx(min(losses), rel=1e-6)  # equal shares of the budget before the joint rescale


def test_chosen_ratio_is_the_tightest_within_the_capacity_kept(book, monkeypatch):
    best, table = SB.choose_ratio(book)
    most = max(t["capacity_gross_per_day"] for t in table)
    assert best["capacity_gross_per_day"] >= SB.KEEP * most
    assert all(t["ratio"] <= best["ratio"] for t in table if t["capacity_gross_per_day"] >= SB.KEEP * most)
    assert [t["ratio"] for t in table] == list(SB.RATIOS)


def test_a_looser_expiry_cap_lets_the_strike_cap_bind_more_often(book):
    tight, loose = SB.size(book, 0.25), SB.size(book, 4.0)
    assert loose["expiry_cap_binds"]["daily"] < tight["expiry_cap_binds"]["daily"]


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
    ts = 3 * 86_400 + 60 * np.arange(n, dtype=np.int64)  # starts on a Sunday, whole minutes
    close = 100.0 * np.exp(np.cumsum(rng.normal(0.0, 0.0004, n)))
    hi, lo = close * 1.0003, close * 0.9997
    monkeypatch.setattr(SW.io, "index_minutes", lambda sym: (ts, hi, lo, close))
    gap, flip, wick = SW.run_prices("BTC")
    h = [r for r in gap if r["kind"] == "hourly"]
    assert [r["window_min"] for r in h] == [1, 2, 5, 10, 15, 30]
    assert h[0]["gap_max"] == pytest.approx(0.0, abs=1e-9)  # a one-minute window is the last print
    assert all(a["gap_q99"] <= b["gap_q99"] for a, b in zip(h[:-1], h[1:]))
    assert all(a["bad_minute_shift_q99.99"] > b["bad_minute_shift_q99.99"] for a, b in zip(h[:-1], h[1:]))
    f = [r["flip_mean"] for r in flip if r["kind"] == "hourly"]
    assert f == sorted(f) and f[-1] > 0.03
    assert wick["minute_range"]["max"] == pytest.approx(0.0006, rel=0.01)
    assert {r["kind"] for r in gap} == {"hourly", "daily"}  # 45 days hold too few Fridays for the weekly table

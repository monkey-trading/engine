"""These tests check the `binproposal` stage and the quoted level of `opts.quote`.

They check the stage's limits on the quoted level, on an index series whose steps are known. They also check the
proposal that the stage writes.
"""

import numpy as np
import pytest

from opts import quote as Q
from opts import stage_binproposal as SP

# PROFILE holds the factor of each UTC hour.
PROFILE = [0.8] * 12 + [1.2] * 12
SHORT = {"ratios": {"hourly": 0.5, "daily": 0.7, "weekly": 0.75}, "hour_profile": PROFILE}


@pytest.fixture
def index(monkeypatch):
    n_h = 24 * 40
    ts_h = 3_600_000 * np.arange(n_h, dtype=np.int64)
    # The values run from 50 to 56.
    close_h = 50.0 + np.arange(n_h) % 7
    n_m = 60 * 24 * 10
    ts_m = 60_000 * np.arange(n_m, dtype=np.int64)
    # The steps are 0.1 or 0.2 a minute.
    close_m = 50.0 + 0.1 * (np.arange(n_m) % 3)

    def dvol(cur, resolution):
        return (ts_h, close_h, close_h) if resolution == 3600 else (ts_m, close_m, close_m)

    monkeypatch.setattr(SP.io, "dvol", dvol)
    monkeypatch.setattr(Q.io, "dvol", dvol)
    return close_h, close_m


def test_the_ratio_of_the_life_left_runs_smoothly_between_the_hourly_daily_and_weekly_ones():
    r = SHORT["ratios"]
    assert float(Q.ratio_at(r, 0.25)) == 0.5 and float(Q.ratio_at(r, 1.0)) == 0.5 and float(Q.ratio_at(r, 24.0)) == 0.7 and float(Q.ratio_at(r, 168.0)) == 0.75
    assert float(Q.ratio_at(r, 500.0)) == 0.75
    # A life of the square root of 24 hours is half way between an hour and a day in the logarithm.
    assert float(Q.ratio_at(r, 24.0 ** 0.5)) == pytest.approx(0.6)
    life = np.linspace(1.0, 168.0, 400)
    assert np.all(np.diff(Q.ratio_at(r, life)) >= 0)


def test_the_quoted_level_is_the_index_times_the_ratio_of_the_life_left_and_the_factor_of_its_hour(index):
    lv = Q.levels_at("BTC", SHORT, "hourly", 0.5)
    # Hour 0 has the index 50, and hour 13 has the index 56, which is 50 + 13 % 7.
    assert lv[0] == pytest.approx(50.0 * 0.5 * 0.8) and lv[13] == pytest.approx(56.0 * 0.5 * 1.2)
    # A daily bet in its last hour ends in the hour from 07:00 to 08:00, which has the factor 0.8. It is quoted at the
    # hourly ratio.
    assert Q.levels_at("BTC", SHORT, "daily", 1.0)[0] == pytest.approx(50.0 * 0.5 * 0.8)
    # Half an hour from the end, it is also quoted at the hourly ratio.
    assert Q.levels_at("BTC", SHORT, "daily", 0.5)[0] == pytest.approx(50.0 * 0.5 * 0.8)


def test_every_level_a_bound_must_hold_is_listed(index):
    lv = Q.bound_levels("BTC", SHORT)
    lo, hi = min(float(x.min()) for x in lv), max(float(x.max()) for x in lv)
    # The highest level is the top index value, 56, times the weekly ratio, 0.75, at the factor of 1 that `bound_levels`
    # assumes for a whole day. No bet is quoted at 0.75 * 1.2.
    assert lo == pytest.approx(50.0 * 0.5 * 0.8) and hi == pytest.approx(56.0 * 0.75)


def test_bounds_are_rounded_outward_and_scaled_by_the_largest_ratio(index):
    v = SP.bounds_for("BTC", SHORT)
    close_h, close_m = index
    # The level floor is 50 * 0.4, which is 20. The level ceiling is 1.1 * 56 * 0.75, which is 46.2, and it rounds up
    # to 50.
    assert v["ratio_max"] == pytest.approx(0.75) and v["level_floor_pts"] == 20.0 and v["level_ceiling_pts"] == 50.0
    assert v["step_minute_pts"] >= 0.2 * v["ratio_max"] and v["step_minute_pts"] % 0.25 == 0
    # The index's largest hourly step is 6.
    assert v["step_hour_pts"] >= 6.0 * v["ratio_max"] and v["step_hour_pts"] % 0.5 == 0
    assert v["staleness_ms"] % 60_000 == 0 and v["staleness_ms"] >= 60_000


def test_staleness_is_a_relative_drift_that_moves_a_price_a_cent(index):
    assert SP.stale_drift_limit() == pytest.approx(0.01 / 0.2420)
    close_h, close_m = index
    d = SP.relative_changes(close_m, 5, np.arange(len(close_m)) * 60_000, 60_000)
    assert d.max() == pytest.approx(np.log(50.2 / 50.0)) or d.max() <= np.log(50.2 / 50.0) + 1e-12
    v = SP.bounds_for("BTC", SHORT)
    # The drift of this index is under the limit of 4.1%, so the longest age tried applies.
    assert v["staleness_ms"] == 30 * 60_000


def test_history_never_breaks_the_bounds_it_set_and_the_hits_count_what_exceeds_them(index):
    v = SP.bounds_for("BTC", SHORT)
    rows = {r["bound"].split(" (")[0].split(":")[0]: r for r in SP.hits("BTC", v, SHORT)}
    assert rows["level floor"]["hits"] == 0 and rows["level ceiling"]["hits"] == 0
    assert rows["step per minute"]["hits"] == 0 and rows["step per hour"]["hits"] == 0 and rows["staleness"]["hits"] == 0
    tight = dict(v, step_hour_pts=1.0)
    again = {r["bound"].split(" (")[0].split(":")[0]: r for r in SP.hits("BTC", tight, SHORT)}
    assert again["step per hour"]["hits"] > 0 and again["step per hour"]["share"] == again["step per hour"]["hits"] / again["step per hour"]["observations"]


def test_the_largest_multiple_is_the_hourly_ratio_at_the_busiest_hour_and_the_others_at_the_days_mean():
    assert sorted(Q.all_ratios(SHORT)) == pytest.approx(sorted([0.5 * 1.2, 0.7, 0.75]))


def test_the_weekly_ceiling_is_the_gross_less_the_daily_strikes_a_weekly_push_reaches(tmp_path, monkeypatch):
    import csv
    import json

    from opts import binproposal as P
    from opts import stage_bounds as SB

    for mod in (SP, SB):
        monkeypatch.setattr(mod, "RESULTS", tmp_path)
    monkeypatch.setattr(SP, "bounds_for", lambda cur, short: {"level_floor_pts": 20.0, "level_ceiling_pts": 80.0, "step_minute_pts": 1.0, "step_hour_pts": 5.0,
                                                              "staleness_ms": 60_000, "ratio_max": 0.75})
    monkeypatch.setattr(SP, "hits", lambda cur, v, short: [{"currency": cur, "bound": "level floor", "value": 20.0, "observations": 1, "hits": 0, "share": 0.0}])
    kinds = ("hourly", "daily", "weekly")
    short = {c: SHORT for c in ("BTC", "ETH")}
    rules = {c: {"kinds": {k: {"window_min": 30, "cutoff_min": 45, "alpha": 0.5, "half_width_sd": 2.5, "base_spread": 0.035, "payout_ceiling_usdc": g}
                           for k, g in (("daily", 10_000.0), ("weekly", 100_000.0))}} for c in ("BTC", "ETH")}
    house = {c: {"caps": {k: [0.01, 0.02] for k in ("daily", "weekly")}} for c in ("BTC", "ETH")}
    # A weekly push is a quarter of 1,000. It reaches three daily strikes that sit half a rung off its own.
    for c in rules:
        rules[c]["kinds"]["weekly"]["step_pairs_usd"] = [[1000.0, 100.0]]
    for name, obj in (("short", short), ("binary_rules", rules), ("binary_house", house)):
        (tmp_path / f"{name}.json").write_text(json.dumps(obj))
    for name, rows in (("tail_floors", [{"currency": c, "horizon": h, "k": 1.0, "floor_up": 0.3, "floor_down": 0.7} for c in ("BTC", "ETH") for h in kinds]),):
        with (tmp_path / f"{name}.csv").open("w", newline="") as fh:
            w = csv.DictWriter(fh, fieldnames=list(rows[0]))
            w.writeheader()
            w.writerows(rows)
    out = SP.run(tmp_path)
    for cur in ("BTC", "ETH"):
        e = out["underlyings"][cur]["expiries"]
        # A daily strike's ceiling is its own.
        assert e["daily"]["payout_ceiling_usdc"] == 10_000.0
        assert e["weekly"]["payout_ceiling_gross_usdc"] == 100_000.0 and e["weekly"]["daily_strikes_in_reach"] == 3
        # The weekly ceiling is less each of the three daily strikes at the daily ceiling.
        assert e["weekly"]["payout_ceiling_usdc"] == P.payout_ceiling(100_000.0 - 3 * 10_000.0) == 70_000.0
    assert "max_strike_payout_usdc = \"70000\"" in (tmp_path / "binary_proposal.toml").read_text()


def test_the_weekly_net_is_taken_at_the_smallest_weekly_step_a_week_can_be_listed_with():
    # At $35,000, a week listed at the 10th percentile level has a $600 weekly step and a $200 daily step. A week
    # listed 3% above has a $500 weekly step and a $250 daily step.
    assert SP.net_pair([(600.0, 200.0), (500.0, 250.0), (1000.0, 250.0)]) == (500.0, 250.0)
    # Of the pairs at that step, the one whose push reaches the most daily strikes is taken. The push is a quarter of
    # $2,000. The pair has a $2,000 weekly step and a $500 daily step. The weekly strike sits half of the $500 daily
    # rung, which is $250, off the daily grid.
    assert SP.net_pair([(2000.0, 1000.0), (2000.0, 500.0), (5000.0, 1000.0)]) == (2000.0, 500.0)

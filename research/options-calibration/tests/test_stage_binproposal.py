"""The proposal stage's bounds on the quoted level, on an index series whose steps are known."""

import numpy as np
import pytest

from opts import quote as Q
from opts import stage_binproposal as SP

SHORT = {"ratios": {"hourly": 0.6, "daily": 0.7, "weekly": 0.75}, "ratios_by_hour": [0.5] * 12 + [0.7] * 12}


@pytest.fixture
def index(monkeypatch):
    n_h = 24 * 40
    ts_h = 3_600_000 * np.arange(n_h, dtype=np.int64)
    close_h = 50.0 + np.arange(n_h) % 7  # 50 to 56
    n_m = 60 * 24 * 10
    ts_m = 60_000 * np.arange(n_m, dtype=np.int64)
    close_m = 50.0 + 0.1 * (np.arange(n_m) % 3)  # steps of 0.1 or 0.2 a minute

    def dvol(cur, resolution):
        return (ts_h, close_h, close_h) if resolution == 3600 else (ts_m, close_m, close_m)

    monkeypatch.setattr(SP.io, "dvol", dvol)
    monkeypatch.setattr(Q.io, "dvol", dvol)
    return close_h, close_m


def test_the_quoted_level_is_the_index_times_its_ratio_and_the_hourly_one_follows_the_hour(index):
    lv = Q.quoted_levels("BTC", SHORT)
    assert lv["daily"][0] == pytest.approx(35.0) and lv["weekly"][0] == pytest.approx(37.5)
    assert lv["hourly"][0] == pytest.approx(25.0) and lv["hourly"][13] == pytest.approx(0.7 * 56.0)  # hour 13 of the day, index 50 + 13 % 7


def test_bounds_are_rounded_outward_and_scaled_by_the_largest_ratio(index):
    v = SP.bounds_for("BTC", SHORT)
    close_h, close_m = index
    assert v["ratio_max"] == 0.75 and v["level_floor_pts"] == 25.0 and v["level_ceiling_pts"] == 50.0  # min 0.5 * 50 = 25, max 1.1 * 0.75 * 56 = 46.2
    assert v["step_minute_pts"] >= 0.2 * 0.75 and v["step_minute_pts"] % 0.25 == 0
    assert v["step_hour_pts"] >= 6.0 * 0.75 and v["step_hour_pts"] % 0.5 == 0  # the index's largest hourly step is 6
    assert v["staleness_ms"] % 60_000 == 0 and v["staleness_ms"] >= 60_000


def test_history_never_breaks_the_bounds_it_set_and_the_hits_count_what_exceeds_them(index):
    v = SP.bounds_for("BTC", SHORT)
    rows = {r["bound"].split(" (")[0].split(":")[0]: r for r in SP.hits("BTC", v, SHORT)}
    assert rows["level floor"]["hits"] == 0 and rows["level ceiling"]["hits"] == 0
    assert rows["step per minute"]["hits"] == 0 and rows["step per hour"]["hits"] == 0
    tight = dict(v, step_hour_pts=1.0)
    again = {r["bound"].split(" (")[0].split(":")[0]: r for r in SP.hits("BTC", tight, SHORT)}
    assert again["step per hour"]["hits"] > 0 and again["step per hour"]["share"] == again["step per hour"]["hits"] / again["step per hour"]["observations"]


def test_every_ratio_is_listed_once_for_the_largest(index):
    assert sorted(Q.all_ratios(SHORT)) == sorted([0.5] * 12 + [0.7] * 12 + [0.7, 0.75])

"""These tests check the `shortvol` stage.

They cover the trades of the daily series and the sample of trades that the stage loads. They also cover the estimates
of the ATM level, the hourly implied ratios, the tails, the calendar years and the gaps between near-the-money trades.
"""

import gzip
from datetime import datetime, timezone

import numpy as np
import pytest

from opts import io
from opts import shortvol as S
from opts import stage_short as SS
from opts.common import DAY_MS, HOUR_MS


def ms(y, mo, d, h=0, mi=0):
    return int(datetime(y, mo, d, h, mi, tzinfo=timezone.utc).timestamp() * 1000)


def trades(day_ms, hours, tokens, strikes, iv=50.0, index=60_000.0):
    n = len(hours)
    ts = np.array([day_ms + int(h * HOUR_MS) for h in hours], np.int64)
    names = [f"BTC-{t}-{int(k)}-C" for t, k in zip(tokens, strikes)]
    return ts, names, np.full(n, iv), np.full(n, index), np.ones(n)


def test_daily_trades_keeps_only_the_nearest_eight_oclock_expiry():
    day = ms(2026, 11, 20)
    ts, names, iv, idx, amt = trades(day, [3.0, 3.0, 9.0, 9.0], ["20NOV26", "27NOV26", "21NOV26", "20NOV26"], [60_000] * 4)
    d = SS.daily_trades(ts, names, iv, idx, amt)
    # 03:00 on the 20th takes the 20th's expiry, and 09:00 takes the 21st's.
    assert len(d["ts"]) == 2
    assert list(d["tte_h"]) == [5.0, 23.0]
    assert d["expiry"][0] == ms(2026, 11, 20, 8) and d["expiry"][1] == ms(2026, 11, 21, 8)


def test_estimates_one_level_per_expiry_and_bucket():
    day = ms(2026, 11, 20)
    hours = [2.5 + 0.01 * i for i in range(40)] + [6.5 + 0.01 * i for i in range(40)]
    strikes = [59_800 + 100 * (i % 5) for i in range(80)]
    ts, names, iv, idx, amt = trades(day, hours, ["20NOV26"] * 80, strikes)
    d = SS.daily_trades(ts, names, np.concatenate([np.full(40, 40.0), np.full(40, 60.0)]), idx, amt)
    est = SS.estimates(d, S.BUCKETS_H)
    assert len(est) == 2
    by = {e["bucket"]: e["atm"] for e in est}
    assert by[S.bucket_of(5.4)] == pytest.approx(40.0, abs=1.0) and by[S.bucket_of(1.4)] == pytest.approx(60.0, abs=1.0)


def test_estimates_skips_thin_buckets():
    day = ms(2026, 11, 20)
    ts, names, iv, idx, amt = trades(day, [3.0] * 5, ["20NOV26"] * 5, [60_000, 60_100, 60_200, 59_900, 59_800])
    assert SS.estimates(SS.daily_trades(ts, names, iv, idx, amt), S.BUCKETS_H) == []


def test_the_sample_is_each_days_two_hour_window_and_its_short_pull_whatever_else_a_file_holds(tmp_path, monkeypatch):
    monkeypatch.setattr(io, "RAW", tmp_path)
    day = ms(2026, 11, 20)
    ts, names, iv, idx, amt = trades(day, [3.0, 3.1], ["20NOV26"] * 2, [60_000, 60_100])

    def write(path, rows):
        path.parent.mkdir(parents=True, exist_ok=True)
        with gzip.open(path, "wt") as fh:
            fh.write("ts_ms,instrument,iv,index,amount\n")
            fh.writelines(f"{a},{b},{c},{d},{e}\n" for a, b, c, d, e in rows)

    rows = list(zip(ts, names, iv, idx, amt))
    write(tmp_path / "short" / "BTC" / "2026-11-20.csv.gz", rows)
    # A whole day's file holds the same early trades, one at 12:30 in the window and one at 20:00 outside it.
    extra = trades(day, [12.5, 20.0], ["21NOV26", "21NOV26"], [60_000, 60_000])
    write(tmp_path / "trades" / "BTC" / "2026-11-20.csv.gz", rows + list(zip(*extra)))
    t = SS.load("BTC")
    assert len(t["ts"]) == 3 and sorted(t["tte_h"]) == pytest.approx([4.9, 5.0, 19.5])
    # The trade is not counted twice.
    assert (t["ts"] == ts[0]).sum() == 1


def test_hourly_implied_is_the_median_ratio_by_hour_with_enough_estimates():
    est = [{"bucket": 1, "dvol": 50.0, "atm": 40.0, "ts_ms": 5 * HOUR_MS + i * DAY_MS} for i in range(30)]
    # There are too few of these.
    est += [{"bucket": 1, "dvol": 50.0, "atm": 30.0, "ts_ms": 6 * HOUR_MS + i * DAY_MS} for i in range(5)]
    # These 30 estimates are of the daily class.
    est += [{"bucket": 7, "dvol": 50.0, "atm": 30.0, "ts_ms": 7 * HOUR_MS + i * DAY_MS} for i in range(30)]
    assert SS.hourly_implied(est) == {5: pytest.approx(0.8)}


def test_tails_standardise_by_the_core_and_leave_the_excess_in_the_tails(tmp_path, monkeypatch):
    n = 24 * 400
    rng = np.random.default_rng(7)
    hours = HOUR_MS * np.arange(n, dtype=np.int64)
    # The returns are fat-tailed.
    ret = rng.standard_t(3, n) * 0.001
    dvol = np.full(n + 1, 50.0)
    monkeypatch.setattr(SS.io, "hour_series", lambda cur: (hours, ret, dvol))
    rows, ratios, info, by_year = SS.tails("BTC", tmp_path)
    h = [r for r in rows if r["horizon"] == "hourly"]
    # The core is a standard normal by construction, with half of the mass inside 0.6745.
    z = np.load(tmp_path / "z_BTC_hourly.npy")
    assert np.mean(np.abs(z) < 0.6745) == pytest.approx(0.5, abs=0.01)
    far = [r for r in h if r["k"] == 4.0][0]
    # A t-distribution with 3 degrees of freedom is far fatter than a normal there.
    assert far["up"] > 20 * far["normal_one_side"]
    assert len(ratios["hourly"]) == 24 and info["hourly"]["mult_q999"] > 1.5
    y = [r for r in by_year if r["horizon"] == "hourly" and r["k"] == 1.0]
    # The test's hours start at the epoch and run 400 days.
    assert [r["year"] for r in y] == [1970, 1971] and y[0]["n"] > 8000


def test_a_timestamp_belongs_to_its_utc_calendar_year():
    # These timestamps are the ends and the starts of 2023 and 2024.
    ms = np.array([1672531199999, 1672531200000, 1704067199999, 1704067200000], np.int64)
    assert SS.utc_year(ms).tolist() == [2022, 2023, 2023, 2024]


def collected(hours_by_bucket_group):
    """Returns the `near` and `unusable` rows that `SS.estimates` collects for one expiry.

    Each group in `hours_by_bucket_group` holds the hours of the day of the near-the-money trades of one bucket.
    """
    day = ms(2026, 11, 20)
    hours = [h for g in hours_by_bucket_group for h in g]
    strikes = [59_900 + 100 * (i % 3) for i in range(len(hours))]
    ts, names, iv, idx, amt = trades(day, hours, ["20NOV26"] * len(hours), strikes)
    collect = {}
    SS.estimates(SS.daily_trades(ts, names, iv, idx, amt), S.BUCKETS_H, collect=collect)
    return collect


def test_a_gap_that_crosses_a_bucket_edge_is_counted():
    # 07:00 is an hour to expiry, which is the edge between the 1-2 hour bucket and the half hour to 1 hour one. The
    # last trade before it is at 06:55, and the next is at 07:20, 25 minutes on. There are at least eight near-the-money
    # trades in each bucket.
    before = [6.1 + 0.08 * i for i in range(9)] + [6.0 + 55 / 60]
    after = [7.0 + 20 / 60 + 0.005 * i for i in range(8)]
    c = collected([before, after])
    gaps, unscored = SS.near_atm_gaps(c["near"], c.get("unusable", []))
    assert unscored == 0 and not c.get("unusable")
    # 07:20 less 06:55 is 25 minutes, and the gap spans the edge between the two buckets.
    assert 25 * 60.0 in [g for _, g in gaps]
    assert max(g for _, g in gaps) == 25 * 60.0


def test_near_atm_gaps_across_a_bucket_with_trades_and_no_level_are_counted_apart():
    e = 1_000_000_000
    near = [(e, 4, 0), (e, 4, 60_000), (e, 1, 2_000_000), (e, 1, 2_030_000), (e + 1, 3, 0), (e + 1, 2, 90_000), (e, 5, 10)]
    gaps, unscored = SS.near_atm_gaps(near, [(e, 2), (e, 3)])
    # The bucket-5 point is out of range, and the expiry `e + 1` has no hole.
    assert sorted(g for _, g in gaps) == [30.0, 60.0, 90.0]
    # The gap from bucket 4 to bucket 1 passes buckets 3 and 2, which have trades and no level.
    assert unscored == 1
    gaps, unscored = SS.near_atm_gaps(near, [])
    # With every bucket usable, or empty, the gap is a gap.
    assert unscored == 0 and sorted(g for _, g in gaps) == [30.0, 60.0, 90.0, 1940.0]


def test_a_bucket_with_too_few_trades_for_a_level_is_collected_as_unusable_and_its_gap_is_not_scored():
    # There are eight trades from 05:20 in the 2-4 hour bucket, three at 06:10 in the 1-2 hour bucket, which is too
    # few, and eight from 07:10 in the bucket under an hour.
    c = collected([[5.0 + 0.05 * i + 1 / 3 for i in range(8)], [6.0 + 1 / 6, 6.0 + 1 / 5, 6.0 + 1 / 4], [7.0 + 1 / 6 + 0.01 * i for i in range(8)]])
    assert [b for _, b in c["unusable"]] == [S.bucket_of(1.8)]
    gaps, unscored = SS.near_atm_gaps(c["near"], c["unusable"])
    # The gap is from the last near-the-money trade before the thin bucket to the first one after it.
    assert unscored == 1
    # No gap across the thin bucket is counted as a gap.
    assert all(g < 600.0 for _, g in gaps)

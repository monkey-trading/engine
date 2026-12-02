"""The readers and groupers that carry units between the raw pulls and the stages."""

import csv
import gzip
from datetime import datetime, timedelta, timezone

import numpy as np
import pytest

from opts import fits, io
from opts import smile as sm
from opts import stage_house as S

HOUR = 3_600_000
WEEK0 = datetime(2024, 10, 28, tzinfo=timezone.utc)


def write_gz(path, header, rows):
    path.parent.mkdir(parents=True, exist_ok=True)
    with gzip.open(path, "wt", newline="") as fh:
        w = csv.writer(fh)
        w.writerow(header)
        w.writerows(rows)


@pytest.fixture
def raw(tmp_path, monkeypatch):
    """A tiny world: 3 cap-study hours, 2 hours of Coinbase candles before them, an index at every hour."""
    import opts.common as common

    first = int(WEEK0.timestamp() * 1000)
    bars = np.zeros((3, 2, 4), np.int32)  # gap, high, low, close in millionths, for two symbols
    bars[:, 0, 3] = [10_000, 20_000, -30_000]
    bars[0, 0, 0] = 5_000
    np.savez(tmp_path / "bars.npz", bars=bars, symbols=np.array(["BTC-USD", "ETH-USD"]), unit=np.float64(1e6), week0=np.str_(WEEK0.isoformat()))
    monkeypatch.setattr(common, "CAP_BARS", tmp_path / "bars.npz")
    monkeypatch.setattr(common, "HISTORY_START", WEEK0 - timedelta(hours=2))
    monkeypatch.setattr(io, "RAW", tmp_path / "raw")
    t0 = first // 1000
    closes = [100.0, 110.0, 121.0]  # candles at t0-3h, t0-2h, t0-1h
    write_gz(tmp_path / "raw" / "hours" / "BTC-USD.csv.gz", ["ts_s", "low", "high", "open", "close"],
             [[t0 - 3600 * (3 - i), 0, 0, 0, c] for i, c in enumerate(closes)])
    # the index at the start of each of the five hours and the hour after
    write_gz(tmp_path / "raw" / "dvol" / "BTC_3600.csv.gz", ["ts_ms", "open", "high", "low", "close"],
             [[first + HOUR * (i - 2), 50.0 + i, 0, 0, 0] for i in range(6)])
    return first


def test_hour_series_splices_candles_before_the_cap_hours_and_aligns_the_index(raw):
    hours, ret, d = io.hour_series("BTC")
    assert len(hours) == 5 and hours[2] == raw and hours[0] == raw - 2 * HOUR
    assert ret[0] == pytest.approx(np.log(110.0 / 100.0))  # an hour's close over the close before it
    assert ret[1] == pytest.approx(np.log(121.0 / 110.0))
    assert ret[2:].tolist() == pytest.approx([0.015, 0.02, -0.03])  # close plus the gap (first hour only)
    assert d.tolist() == [50.0, 51.0, 52.0, 53.0, 54.0, 55.0]  # the index at each hour's start, plus one past the end
    assert len(io.hour_series("BTC", only_cap_hours=True)[0]) == 3


def test_a_missing_candle_leaves_a_missing_return(raw, tmp_path):
    write_gz(tmp_path / "raw" / "hours" / "BTC-USD.csv.gz", ["ts_s", "low", "high", "open", "close"],
             [[raw // 1000 - 3600, 0, 0, 0, 121.0]])  # only the last candle: no earlier close to compare with
    assert np.isnan(io.hour_series("BTC")[1][:2]).all()


def test_beta_and_residuals_use_the_same_expiry_day_changes(monkeypatch, tmp_path):
    ts = [int(datetime(2025, 1, d, 13, tzinfo=timezone.utc).timestamp() * 1000) for d in (1, 2, 3)]
    monkeypatch.setattr(S.io, "dvol", lambda cur, res: (np.array(ts), np.array([50.0, 52.0, 56.0]), np.zeros(3)))
    rows = [{"date": f"2025-01-0{d}", "cls": c, "expiry_ms": 1, "atm": a, "skew": -2.0 * d, "curv": 3.0, "rmse": 1.0}
            for c in ("weekly", "monthly") for d, a in ((1, 60.0), (2, 63.0), (3, 69.0))]
    beta, res = S.residuals(rows, "BTC")
    assert beta["weekly"] == pytest.approx(1.5)  # atm +3 and +6 against the index's +2 and +4
    assert res["weekly"].shape == (2, 3) and np.allclose(res["weekly"][:, 0], 0.0, atol=1e-9)
    assert np.allclose(res["weekly"][:, 1], -2.0) and np.allclose(res["weekly"][:, 2], 0.0)


def test_group_classes_trades_by_expiry_and_keeps_the_window(monkeypatch):
    exp = sm.parse("BTC-25DEC26-90000-C")[0]
    now = exp - 5 * 86_400_000
    ts = np.array([now - HOUR, now, now + 1000, now + 2 * HOUR])
    names = ["BTC-25DEC26-90000-C", "BTC-25DEC26-80000-P", "BTC-3DEC26-80000-P", "BTC-25DEC26-70000-P"]
    g = fits._group(ts, names, np.array([60.0] * 4), np.full(4, 80_000.0), np.ones(4), now - 1, now + HOUR)
    assert list(g) == [("weekly", exp)]  # the 3 Dec expiry is a Thursday, and two trades fall outside the window
    assert g[("weekly", exp)][:, 0].tolist() == [80_000.0]  # the 90,000 call came an hour before the window


def test_states_need_both_classes_on_a_day():
    rows = [{"date": "2025-01-01", "cls": "weekly", "atm": 50, "skew": -1, "curv": 2, "rmse": 1.0},
            {"date": "2025-01-01", "cls": "monthly", "atm": 55, "skew": -2, "curv": 3, "rmse": 1.0},
            {"date": "2025-01-02", "cls": "weekly", "atm": 51, "skew": -1, "curv": 2, "rmse": 1.0},
            {"date": "2025-01-03", "cls": "weekly", "atm": 52, "skew": -1, "curv": 2, "rmse": 99.0},
            {"date": "2025-01-03", "cls": "monthly", "atm": 56, "skew": -1, "curv": 2, "rmse": 1.0}]
    assert S.states_of(rows).tolist() == [[50, -1, 2, 55, -2, 3]]

"""Tests the data derivation on small synthetic inputs.

The tests cover gap cleaning, holidays, hedge detection, the weekly check and the calibration outputs.
"""

import csv
import gzip
import json
from collections import defaultdict
from datetime import date, timedelta

import numpy as np
import pytest

from derive import markets, papertrade


def bars_at(hours, gaps):
    """Returns flat bars at `hours` after `WEEK0`, where bar i opens `gaps[i]` above the previous close."""
    ts = np.array([int(markets.WEEK0.timestamp()) + 3600 * h for h in hours])
    close = np.ones(len(hours))
    open_ = close * np.exp(np.array(gaps))
    close = open_.copy()
    for i in range(1, len(hours)):
        open_[i] = close[i - 1] * np.exp(gaps[i])
        close[i] = open_[i]
    return ts, open_, open_.copy(), open_.copy(), close


def gaps_of(grid, hours):
    return grid[hours, 0] / markets.UNIT


def test_continuous_gaps_keep_breaks_weekends_and_holidays_only():
    thanksgiving = (date(2024, 11, 28) - markets.WEEK0.date()).days * 24
    hours = [0, 1, 3, 9, 100, 106, thanksgiving + 10, thanksgiving + 16, 200, 250]
    gaps = [0.0, 0.01, 0.02, 0.03, 0.0, 0.04, 0.0, 0.05, 0.0, 0.06]
    grid = markets.hourly_grid(*bars_at(hours, gaps), kind="continuous")
    got = gaps_of(grid, hours)
    assert got[1] == 0.0  # A one-hour step is contract alternation, so the gap is dropped.
    assert got[2] == pytest.approx(0.02, abs=1e-6)  # The daily break keeps its gap.
    assert got[3] == 0.0  # A six-hour hole on a weekday is a contract switch, so the gap is dropped.
    assert got[5] == 0.0
    assert got[7] == pytest.approx(0.05, abs=1e-6)  # A holiday halt keeps its gap.
    assert got[9] == pytest.approx(0.06, abs=1e-6)  # A step of 50 hours is a weekend, so the gap is kept.


def test_share_gaps_are_kept_and_folded_indices_move_weekday_gaps_into_the_bar():
    hours, gaps = [0, 18, 85], [0.0, 0.02, 0.03]
    session = markets.hourly_grid(*bars_at(hours, gaps), kind="session")
    assert gaps_of(session, hours)[1] == pytest.approx(0.02, abs=1e-6)
    folded = markets.hourly_grid(*bars_at(hours, gaps), kind="folded")
    assert folded[18, 0] == 0 and folded[18, 3] / markets.UNIT == pytest.approx(0.02, abs=1e-6)
    assert folded[85, 0] / markets.UNIT == pytest.approx(0.03, abs=1e-6)  # A weekend stays a gap.


def test_us_closure_dates():
    days = markets.us_closure_dates([2024, 2025, 2027])
    assert {date(2024, 11, 28), date(2024, 11, 29), date(2025, 4, 18), date(2027, 6, 18), date(2025, 1, 20)} <= days
    assert date(2024, 12, 20) not in days


def test_weekly_check_matches_a_series_against_itself():
    rng = np.random.default_rng(0)
    level = np.cumsum(rng.normal(0, 0.001, markets.HOURS))
    grid = np.zeros((markets.HOURS, 4), dtype=np.int32)
    grid[1:, 3] = np.round(np.diff(level) * markets.UNIT)
    closes = np.exp(np.cumsum(grid[:, 3] / markets.UNIT))
    fridays = [w * 168 + 119 for w in range(markets.WEEKS)]
    ts = np.array([markets.WEEK0.timestamp() + 3600 * h for h in fridays])
    corr, ratio = markets.weekly_check(grid, ts, closes[fridays])
    assert corr == pytest.approx(1.0) and ratio == pytest.approx(1.0)


def positions(rows):
    keys = ("user", "asset", "side", "open_order", "close_order", "notional", "open_block", "close_block")
    cols = {k: np.array([r[i] for r in rows], dtype=float if k in ("close_order", "notional", "close_block") else np.int64) for i, k in enumerate(keys)}
    cols["id"] = np.arange(len(rows))
    return cols


def test_hedges_flag_both_legs_within_and_across_accounts():
    pos = positions([
        (1, 0, 1, 100, 500, 10.0, 1, 5),  # Account 1 is long.
        (1, 0, -1, 200, 400, 10.0, 2, 4),  # Account 1 then goes short while the long is open, which is a hedge.
        (2, 0, 1, 300, 900, 7.0, 3, 9),  # Account 2 trades alone, so its position is directional.
        (3, 0, 1, 1000, 2000, 5.0, 10, 20),  # Accounts 3 and 4 pair up.
        (4, 0, -1, 1100, 2100, 5.0, 11, 21),  # They open and close within two blocks of each other.
        (5, 0, -1, 1200, 2200, 6.0, 12, 22),  # This position has a different notional, so it makes no pair.
    ])
    assert papertrade.hedges(pos).tolist() == [1.0, 1.0, 0.0, 1.0, 1.0, 0.0]


def test_a_hedge_counts_only_the_notional_it_offsets_and_offsets_it_once():
    pos = positions([
        (1, 0, 1, 100, 900, 20.0, 1, 9),  # Account 1 is long 20.
        (1, 0, -1, 200, 900, 10.0, 2, 9),  # A short offsets half of the long.
        (1, 0, -1, 300, 900, 10.0, 3, 9),  # Another short offsets the other half.
        (1, 0, -1, 400, 900, 10.0, 4, 9),  # A third short has nothing left to offset.
        (2, 0, 1, 100, 900, 10.0, 1, 9),  # Account 2 is long 10.
        (2, 0, -1, 200, 300, 10.0, 2, 3),  # A short offsets the long and then closes.
        (2, 0, -1, 400, 900, 10.0, 4, 9),  # A later short offsets the long again.
        (2, 0, -1, 500, 900, 10.0, 5, 9),  # The next short does not, because the long is already offset.
    ])
    assert papertrade.hedges(pos).tolist() == [1.0, 1.0, 1.0, 0.0, 1.0, 1.0, 1.0, 0.0]
    partial = positions([(1, 0, 1, 100, 900, 20.0, 1, 9), (1, 0, -1, 200, 900, 10.0, 2, 9)])
    assert papertrade.hedges(partial).tolist() == [0.5, 1.0]


def test_margin_buys_notional_band_by_band():
    # BTC-USD has a margin of 10% up to $1M of notional and 20% above that. The share has 10% up to $500k, 20% up to
    # $2M and 50% above that. These bands apply as `staircase` in `crates/core/src/market/mod.rs` applies them. At a
    # leverage of 10:1, $1M of margin buys $5.5M of BTC and $3.3M of the share, and not $10M.
    btc = [{"up_to": "1000000", "bps": 1000}, {"bps": 2000}]
    share = [{"up_to": "500000", "bps": 1000}, {"up_to": "2000000", "bps": 2000}, {"bps": 5000}]
    margin, leverage = np.array([1e4, 1e6]), np.array([10.0, 1000.0])
    assert papertrade.mapped_notional(margin, leverage, btc, "capped").tolist() == pytest.approx([1e5, 5.5e6])
    assert papertrade.mapped_notional(margin, leverage, share, "capped").tolist() == pytest.approx([1e5, 3.3e6])


# A UTC midnight, at day 19675 since the Unix epoch. The block clock in these tests runs 100 seconds per block.
D0 = 1_699_920_000
# Each position is (user, side, margin, leverage, open block, close block, exit, adjusted PnL, fee). Blocks 0 and 3456
# are anchored to D0 and D0 plus four days. Days 0 and 3 are therefore partial: the first open lands after the start
# of day 0, and the last close lands before the end of day 3. Their flow is very different from the full days' flow.
POSITIONS = [
    ("0xa1", -1, 1e6, 1000, 72, 108, 49900, 1.6e6, 3.2e4),  # Day 0 has two very large shorts at 1000x.
    ("0xa2", -1, 1e6, 1000, 72, 108, 49900, 1.6e6, 3.2e4),
    ("0xa3", 1, 1e3, 10, 1692, 1728, 50100, 16, 0.32),  # Day 1 is a full day.
    ("0xa4", 1, 1e3, 10, 1692, 1728, 50100, 16, 0.32),
    ("0xa5", 1, 1e3, 10, 1728, 1764, 50100, 16, 0.32),  # Day 2 is a full day.
    ("0xa6", 1, 1e3, 10, 1728, 1764, 50100, 16, 0.32),
    ("0xa7", -1, 1e5, 500, 2628, 2664, 50050, -4e4, 800),  # Day 3 has one very large short at 500x.
]


def calibrate_logs(tmp_path):
    """Writes the synthetic paper-trading logs and Binance klines, runs `derive`, and returns the output directory."""

    def words(*values):
        return "0x" + "".join(f"{int(round(v)) % (1 << 256):064x}" for v in values)

    def open_row(pid, user, side, margin, leverage, block, index):
        row = [block, 0, index, [papertrade.OPEN, hex(pid), user]]
        return row + [words(0, int(side > 0), 0, 50000 * 10, margin * 1e18, leverage)]

    def close_row(pid, user, exit_, adjusted, fee, block, index):
        row = [block, 0, index, [papertrade.CLOSE, hex(pid), user]]
        return row + [words(exit_ * 10, adjusted * 1e18, adjusted * 1e18, 0, fee * 1e18)]

    raw = tmp_path / "raw"
    by_block = defaultdict(list)
    for pid, (user, side, margin, lev, open_b, close_b, exit_, adjusted, fee) in enumerate(POSITIONS, start=1):
        by_block[open_b].append(open_row(pid, user, side, margin, lev, open_b, len(by_block[open_b])))
        by_block[close_b].append(close_row(pid, user, exit_, adjusted, fee, close_b, len(by_block[close_b])))
    (raw / "logs").mkdir(parents=True)
    for block, rows in sorted(by_block.items()):
        with gzip.open(raw / "logs" / f"{block}.jsonl.gz", "wt") as fh:
            for row in sorted(rows, key=lambda r: r[2]):
                fh.write(json.dumps(row) + "\n")
    (raw / "manifest.json").write_text(json.dumps({"from_block": 0, "last_block_pulled": 3456}))
    (raw / "block_times.csv").write_text(f"block,timestamp\n0,{D0}\n3456,{D0 + 4 * 86400}\n")
    klines = [[h * 3_600_000, 50000.0, 50000.0, 50000.0, 50000.0, 1.0] for h in range(D0 // 3600, D0 // 3600 + 97)]
    binance = tmp_path / "raw_markets" / "binance"
    binance.mkdir(parents=True)
    with gzip.open(binance / "BTCUSDT_1h_papertrade.json.gz", "wt") as fh:
        json.dump(klines, fh)
    out = tmp_path / "derived"
    papertrade.derive(raw, tmp_path / "raw_markets", out)
    return out


def read_csv(path):
    with path.open() as fh:
        return list(csv.DictReader(fh))


def test_flow_sizes_leverage_and_long_share_come_from_full_days_only(tmp_path):
    out = calibrate_logs(tmp_path)
    summary = json.loads((out / "papertrade_summary.json").read_text())

    # Only the four positions that open on days 1 and 2 reach the full-day sample that the profiles use.
    assert summary["days"] == 3.0
    assert summary["full_days_positions"] == 4
    assert summary["full_days_hedged_share_of_notional"] == 0.0

    # The flow profile holds only those four longs. It has one directional class, the 1-50 leverage bin and $4k of
    # margin. The shorts of the partial days, at 1000x and 500x, appear in no bin.
    (flow,) = read_csv(out / "papertrade_flow.csv")
    assert flow["kind"] == "directional" and int(flow["hold_class_h"]) == 1
    assert flow["leverage_bin"] == "1-50"
    assert float(flow["positions"]) == 4.0
    assert float(flow["notional_usd"]) == 40000.0
    assert float(flow["margin_usd"]) == 4000.0
    assert float(flow["long_share"]) == 1.0

    # The hedged kind has no weight in the full-day sample, so the profiles emit no rows for it. Normalising
    # by its weights would divide by zero. Every row that the profiles emit is finite.
    size_rows = read_csv(out / "papertrade_sizes.csv")
    assert {r["kind"] for r in size_rows} == {"directional"}
    assert all(np.isfinite(float(r["margin_share"])) for r in size_rows)
    # All four full-day positions map to a single notional for each schedule, so each margin share jumps straight
    # from 0 to 1. A leak from a partial day, at a mapped notional of 1e6 or 5e5, would land in between.
    assert {float(r["margin_share"]) for r in size_rows} == {0.0, 1.0}

    # The leverage profile holds only the 1-50 bin, with all $4k of the full-day margin.
    lev = [r for r in read_csv(out / "papertrade_leverage.csv") if r["kind"] == "directional"]
    assert {r["leverage_bin"] for r in lev} == {"1-50"}
    assert {float(r["margin_usd"]) for r in lev} == {4000.0}

    # The long-share fit sees the same days. Every sampled open is long, over the two consecutive hours of days 1 and
    # 2. The shorts of the partial days would pull the mean below 1.
    assert summary["long_share_mean"] == 1.0
    assert summary["long_share_resid_sd"] == 0.0
    assert summary["hours"] == 1

    # In the daily CSV, the `full_day` flag is False for the partial days at the edges and True for the middle days.
    daily = read_csv(out / "papertrade_daily.csv")
    assert [r["full_day"] for r in daily] == ["False", "True", "True", "False"]
    assert [int(r["positions"]) for r in daily] == [2, 2, 2, 1]

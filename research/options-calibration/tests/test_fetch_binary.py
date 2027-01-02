"""These tests check the pulls that the binary stages read.

For each pull, they check what it asks for and what it writes, with the network replaced.
"""

import gzip
from datetime import datetime, timezone

import pytest

from opts import fetch

DAY = datetime(2026, 11, 20, tzinfo=timezone.utc)
MS = int(DAY.timestamp() * 1000)


def read(path):
    with gzip.open(path, "rt") as fh:
        return fh.read().splitlines()


@pytest.fixture
def raw(tmp_path, monkeypatch):
    monkeypatch.setattr(fetch, "RAW", tmp_path)
    return tmp_path


def test_short_pull_asks_for_the_six_hours_and_keeps_the_expiries_of_the_day_and_the_next(raw, monkeypatch):
    asked = []

    def fake(cur, start, end, host=None):
        asked.append((cur, start - MS, end - MS))
        return [(MS + 3_600_000 * 3, "BTC-20NOV26-60000-C", 40.0, 60_000.0, 1.0),
                (MS + 3_600_000 * 3, "BTC-27NOV26-60000-C", 45.0, 60_000.0, 1.0),
                (MS + 3_600_000 * 4, "BTC-21NOV26-60000-P", 41.0, 60_000.0, 1.0),
                (MS + 3_600_000 * 5, "BTC-22NOV26-60000-P", 41.0, 60_000.0, 1.0)]

    monkeypatch.setattr(fetch, "fetch_trades", fake)
    fetch.stage_short("BTC", DAY, DAY)
    assert asked == [("BTC", 2 * 3_600_000, 8 * 3_600_000)]
    lines = read(raw / "short" / "BTC" / "2026-11-20.csv.gz")
    # The file holds a header and the trades with the 20th's and 21st's expiries.
    assert len(lines) == 3 and "27NOV26" not in "".join(lines) and "22NOV26" not in "".join(lines)
    asked.clear()
    # A second run finds the file, and asks for nothing.
    fetch.stage_short("BTC", DAY, DAY)
    assert asked == []


def test_trades_pull_reads_two_hours_a_day_and_a_whole_day_every_seventh_unless_windows_only(raw, monkeypatch):
    asked = []
    monkeypatch.setattr(fetch, "fetch_trades", lambda cur, s, e, host=None: asked.append((e - s) // 3_600_000) or [])
    fetch.stage_trades("BTC", DAY, DAY.replace(day=22))
    assert asked == [24, 2, 2]
    asked.clear()
    for p in (raw / "trades" / "BTC").glob("*"):
        p.unlink()
    fetch.stage_trades("BTC", DAY, DAY.replace(day=22), windows_only=True)
    assert asked == [2, 2, 2]


def test_book_snapshots_read_both_venues_best_first(monkeypatch):
    cb = {"bids": [["99.9", "1.5", "id"], ["99.8", "2", "id"]], "asks": [["100.1", "1", "id"]]}
    kr = {"XXBTZUSD": {"bids": [["59000.5", "0.3", 1700000000]], "asks": [["59001.0", "0.2", 1700000000]]}}
    monkeypatch.setattr(fetch, "get", lambda url, params: cb if "coinbase" in url else {"result": kr})
    assert fetch.book_snapshot("coinbase", "BTC-USD") == ([(99.9, 1.5), (99.8, 2.0)], [(100.1, 1.0)])
    assert fetch.book_snapshot("kraken", "BTC-USD") == ([(59000.5, 0.3)], [(59001.0, 0.2)])


def test_depth_pull_writes_a_file_for_each_venue_and_market(raw, monkeypatch):
    monkeypatch.setattr(fetch, "book_snapshot", lambda venue, sym: ([(99.0, 1.0)], [(101.0, 2.0)]))
    monkeypatch.setattr(fetch.time, "sleep", lambda s: None)
    fetch.stage_depth(1, 0)
    files = sorted(p.relative_to(raw).parts[1:3] for p in (raw / "depth").rglob("*.csv.gz"))
    assert files == [("coinbase", "BTC-USD"), ("coinbase", "ETH-USD"), ("kraken", "BTC-USD"), ("kraken", "ETH-USD")]
    one = next((raw / "depth" / "kraken" / "ETH-USD").glob("*.csv.gz"))
    assert read(one) == ["side,price,size", "b,99.0,1.0", "a,101.0,2.0"]

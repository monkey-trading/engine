"""The recorder's books against frames the trading server's adapter tests recorded from the venues
(`crates/node/src/feeds/`), and the recording node's config against `config/dev.toml`."""

import json
from pathlib import Path

import pytest

from fetch import node_config, record_venues as rv

FRAMES = json.loads((Path(__file__).parent / "venue_frames.json").read_text())
REPO = Path(__file__).resolve().parents[3]


class Lines:
    def __init__(self):
        self.lines = []

    def write(self, line):
        self.lines.append(line.split())


def state():
    return {"books": {s: rv.Book() for s in rv.SYMBOLS}, "last_top": {}, "sequence": None}


def test_kraken_checksums_hold_through_the_recorded_updates():
    s, out = state(), Lines()
    rv.kraken_handle(FRAMES["kraken_snapshot"], 1, s, out)
    for update in FRAMES["kraken_updates"]:
        rv.kraken_handle(update, 2, s, out)
    tops = [(line[4], line[5]) for line in out.lines if line[0] == "B"]
    assert tops[0] == ("2387.34", "2387.35")
    # Every recorded update matched Kraken's checksum, so the book kept its ten levels a side.
    assert len(s["books"]["ETH"].bids.levels) == 10 and len(s["books"]["ETH"].asks.levels) == 10


def test_a_kraken_checksum_mismatch_resets_the_connection():
    s, out = state(), Lines()
    rv.kraken_handle(FRAMES["kraken_snapshot"], 1, s, out)
    bad = FRAMES["kraken_updates"][0].replace("3352854302", "3352854303")
    with pytest.raises(rv.Reset):
        rv.kraken_handle(bad, 2, s, out)


def test_coinbase_writes_the_top_at_the_latest_event_time_and_resets_on_a_gap():
    s, out = state(), Lines()
    rv.coinbase_handle(FRAMES["coinbase_snapshot"], 1, s, out)
    assert out.lines[-1][:6] == ["B", "ETH", "1", str(rv.iso_ms("2026-10-20T09:51:15.714274Z")), "2376.8", "2376.81"]
    rv.coinbase_handle(FRAMES["coinbase_update"], 2, s, out)
    # The update adds bids below the top: the top is unchanged, so nothing more is written.
    assert len(out.lines) == 1
    with pytest.raises(rv.Reset):
        rv.coinbase_handle(FRAMES["coinbase_update"].replace('"sequence_num":12', '"sequence_num":14'), 3, s, out)


def test_exchange_snapshot_sets_the_book():
    s, out = state(), Lines()
    rv.exchange_handle(FRAMES["exchange_snapshot"], 1, s, out)
    book = s["books"]["BTC"]
    assert book.top() == ("64979.22", "64979.23")


def test_a_crossed_book_is_not_written():
    book = rv.Book()
    book.bids.set("101", 1.0)
    book.asks.set("100", 1.0)
    assert book.top() is None


def test_the_best_level_survives_removals():
    side = rv.Side(bid=True)
    for price in ("100", "101", "99"):
        side.set(price, 1.0)
    side.set("101", 0.0)
    assert side.best() == (100.0, "100")


def test_the_node_config_prices_three_crypto_markets_from_four_connections():
    text = node_config.node_config((REPO / "config/dev.toml").read_text(), "/data")
    assert 'provider = "venues"' in text
    assert text.count("[[feeds.venues.connections]]") == 4
    assert 'symbol = "SOL-USD"' in text and "market = 3\nmax_close_spread_bps = 30" in text
    assert 'log_dir = "/data/log"' in text


def test_an_unchanged_top_writes_its_stamp_at_most_once_a_second():
    s, out = state(), Lines()
    book = s["books"]["BTC"]
    book.bids.set("100", 1.0)
    book.asks.set("101", 1.0)
    for ms in (1000, 1500, 2000, 2100, 3200):
        rv.write_top(out, s, "BTC", 0, ms)
    assert [(line[0], line[3]) for line in out.lines] == [("B", "1000"), ("K", "2000"), ("K", "3200")]

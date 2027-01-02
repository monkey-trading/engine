"""Tests of the venue recorder, the recording node's config and the extraction of log segments into quotes.

The recorder's books are checked against frames that the trading server's adapter tests recorded from the venues
(`crates/node/src/feeds/`). The recording node's config is checked against `config/dev.toml`.
"""

import json
from pathlib import Path

import pytest

from fetch import node_config, record_venues as rv

FRAMES = json.loads((Path(__file__).parent / "venue_frames.json").read_text())
REPO = Path(__file__).resolve().parents[3]


class Lines:
    """A stand-in for the recorder's writer that stores each written line as a list of its fields."""

    def __init__(self):
        self.lines = []

    def write(self, line):
        self.lines.append(line.split())


def state():
    """Returns the state of a new connection."""
    return rv.fresh_state()


def test_kraken_checksums_hold_through_the_recorded_updates():
    s, out = state(), Lines()
    rv.kraken_handle(FRAMES["kraken_snapshot"], 1, s, out)
    for update in FRAMES["kraken_updates"]:
        rv.kraken_handle(update, 2, s, out)
    tops = [(line[4], line[5]) for line in out.lines if line[0] == "B"]
    assert tops[0] == ("2387.34", "2387.35")
    # Every recorded update matched Kraken's checksum, so the book kept ten levels on each side.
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
    # The update adds bids below the top. The top is unchanged, so nothing more is written.
    assert len(out.lines) == 1
    with pytest.raises(rv.Reset):
        rv.coinbase_handle(FRAMES["coinbase_update"].replace('"sequence_num":12', '"sequence_num":14'), 3, s, out)


def test_a_book_frame_that_fails_part_way_resets_the_connection():
    s, out = state(), Lines()
    out.skipped = 0
    rv.handle_frame(rv.exchange_handle, FRAMES["exchange_snapshot"], 1, s, out)
    # The first change applies. The second change's size is not a number, so the book is half updated.
    bad = json.dumps({"type": "l2update", "product_id": "BTC-USD", "time": "2026-10-20T09:51:15.714274Z",
                      "changes": [["buy", "64979.20", "1.0"], ["sell", "64979.30", "lots"]]})
    with pytest.raises(rv.Reset):
        rv.handle_frame(rv.exchange_handle, bad, 2, s, out)
    # A frame that fails while no book is being updated is skipped, and the connection does not reset.
    s = state()
    rv.handle_frame(rv.exchange_handle, json.dumps({"type": "match", "product_id": "BTC-USD"}), 3, s, out)
    assert out.skipped == 2 and s["updating"] is None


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


def test_a_segment_is_kept_as_its_quotes(tmp_path):
    import gzip

    from fetch import extract_segments

    segment = tmp_path / "000001.jsonl"
    prices = {"seq": 1, "ts": 1000, "cmd": {"type": "prices", "market": 1,
                                            "quotes": [{"source": "coinbase", "ts": 990, "mid": "100.5"},
                                                       {"source": "kraken", "ts": 995, "mid": "100.6"}]}}
    segment.write_text(json.dumps({"seq": 0, "ts": 900, "cmd": {"type": "deposit"}}) + "\n"
                       + json.dumps(prices, separators=(",", ":")) + "\n")
    out = tmp_path / "900-000001.tsv.gz"
    assert extract_segments.extract(segment, out) == 2
    with gzip.open(out, "rt") as fh:
        assert fh.read().splitlines() == ["1000\t1\tcoinbase\t990\t100.5", "1000\t1\tkraken\t995\t100.6"]


def test_a_stopped_logs_newest_segments_are_taken_in_one_pass(tmp_path):
    import gzip

    from fetch import extract_segments

    log, quotes = tmp_path / "log", tmp_path / "quotes"
    log.mkdir()
    quotes.mkdir()

    def prices(ts, mid):
        return json.dumps({"seq": 1, "ts": ts, "cmd": {"type": "prices", "market": 1,
                                                       "quotes": [{"source": "kraken", "ts": ts - 5, "mid": mid}]}},
                          separators=(",", ":"))

    for i in range(extract_segments.KEEP + 2):
        (log / f"{i:06}.jsonl").write_text(prices(1000 + i, "100.5") + "\n")
    (log / "manifest.jsonl").write_text("{}\n")
    # The segment that the stopped node was writing ends in the middle of a line.
    last = log / f"{extract_segments.KEEP + 2:06}.jsonl"
    last.write_text(prices(5000, "101.5") + "\n" + prices(5001, "101.6")[:-10])

    # The running loop's pass leaves the newest KEEP segments alone, and removes each segment that it extracts.
    assert extract_segments.sweep(log, quotes) == 3
    assert len(list(log.glob("0*.jsonl"))) == extract_segments.KEEP
    # The stopped pass extracts every segment that is left, without the unfinished line, and removes none.
    assert extract_segments.sweep(log, quotes, stopped=True) == extract_segments.KEEP
    assert len(list(log.glob("0*.jsonl"))) == extract_segments.KEEP
    assert len(list(quotes.glob("*.tsv.gz"))) == extract_segments.KEEP + 3
    with gzip.open(quotes / f"5000-{last.stem}.tsv.gz", "rt") as fh:
        assert fh.read().splitlines() == ["5000\t1\tkraken\t4995\t101.5"]
    # The running loop's extraction raises on a damaged line. Only a stopped node leaves one, at the end of a log.
    with pytest.raises(json.JSONDecodeError):
        extract_segments.extract(last, tmp_path / "x.tsv.gz")
    # A newest segment that holds only an unfinished line has no first timestamp, so the pass skips it.
    (log / f"{extract_segments.KEEP + 3:06}.jsonl").write_text(prices(6000, "1.0")[:20])
    assert extract_segments.sweep(log, quotes, stopped=True) == 0
    # A second stopped pass finds that every segment is already extracted.
    assert extract_segments.sweep(log, quotes, stopped=True) == 0

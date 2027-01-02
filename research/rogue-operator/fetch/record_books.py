"""Records the best bid and ask and the trades of BTC, ETH and SOL against USD on Coinbase and Kraken.

Usage: python -I fetch/record_books.py <out dir> <seconds>

The engine prices each crypto market from the median of its fresh sources' mids (`crates/core/src/price.rs`).
With Coinbase and Kraken as the two sources, that median is the midpoint of the two venues' book mids. Public
trade histories go back years but carry no book. This script therefore records the books and the trades of both
venues for `<seconds>` seconds. `derive/calibrate.py` then measures, over the same window, how the two-venue
book-mid index moves against the Coinbase trade series that the historical sample is built from.

The script connects to each venue's public WebSocket feed, and reconnects two seconds after a connection fails or
a message does not arrive for 30 seconds. It maintains an order book for each symbol from the feed's snapshots and
updates. It writes a line when the best bid and ask of a symbol change, and a line for each trade.

It writes one gzip file for each venue and each UTC hour, named `<venue>-<YYYYmmddHH>.txt.gz`. The hour is the UTC
hour of the wall clock when the script writes the line. The script closes a file when it writes the first line of
the next hour, so every finished hour can be read while the recording runs. The lines are:

    B <symbol> <receive ns, wall clock> <venue ms> <best bid> <best ask>   top of book changed
    T <symbol> <receive ns, wall clock> <venue ms> <price> <size> <side>   a trade
    R <receive ns>                                                         connection (re)opened

The symbol is `BTC`, `ETH` or `SOL`. The side is the first letter of the side that the venue reports, in the case
that the venue uses.

The messages are untrusted. The script skips and counts each message that does not have the expected fields or
numbers. It writes no book line while the book is empty on either side or crosses, which means that the best bid
is at or above the best ask. It prints the number of skipped messages of each venue when the recording ends. The
script does not compare the two series, which `derive/calibrate.py` does.
"""

import asyncio
import gzip
import json
import sys
import time
from datetime import datetime, timezone
from pathlib import Path

import websockets

SYMBOLS = {"BTC": ("BTC-USD", "BTC/USD"), "ETH": ("ETH-USD", "ETH/USD"), "SOL": ("SOL-USD", "SOL/USD")}
COINBASE_URL = "wss://advanced-trade-ws.coinbase.com"
KRAKEN_URL = "wss://ws.kraken.com/v2"
KRAKEN_DEPTH = 10
MAX_LEVELS = 200_000


class HourlyWriter:
    """Appends lines to one gzip file per UTC hour."""

    def __init__(self, out: Path, venue: str):
        self.out, self.venue = out, venue
        self.hour, self.fh = None, None
        self.skipped = 0

    def write(self, line: str):
        hour = datetime.now(timezone.utc).strftime("%Y%m%d%H")
        if hour != self.hour:
            if self.fh:
                self.fh.close()
            self.hour = hour
            self.fh = gzip.open(self.out / f"{self.venue}-{hour}.txt.gz", "at")
        self.fh.write(line)

    def close(self):
        if self.fh:
            self.fh.close()


def iso_ms(text: str) -> int:
    """Returns the time of an RFC 3339 UTC timestamp, with up to nine fractional digits, as milliseconds since the
    epoch. Digits after the third fractional digit are dropped."""
    head, _, frac = text.rstrip("Z").partition(".")
    base = datetime.strptime(head, "%Y-%m-%dT%H:%M:%S").replace(tzinfo=timezone.utc)
    return int(base.timestamp()) * 1000 + int((frac + "000")[:3])


class Book:
    """The resting quantity at each price level of one symbol's book on one venue, for each side."""

    def __init__(self):
        self.bids, self.asks = {}, {}

    def top(self):
        """Returns the best bid and the best ask as a pair, or `None` when either side is empty or the best bid is
        at or above the best ask."""
        if not self.bids or not self.asks:
            return None
        bid, ask = max(self.bids), min(self.asks)
        return (bid, ask) if bid < ask else None


async def coinbase(out: Path, stop: float):
    """Records Coinbase's `level2` and `market_trades` channels until the time `stop`, in seconds since the epoch,
    and returns the number of messages that it skipped. The book of a symbol starts again from each snapshot. A
    book that has more than `MAX_LEVELS` levels on a side counts as a skipped message."""
    writer = HourlyWriter(out, "coinbase")
    product = {v[0]: k for k, v in SYMBOLS.items()}
    while time.time() < stop:
        books = {s: Book() for s in SYMBOLS}
        last_top = {}
        try:
            async with websockets.connect(COINBASE_URL, max_size=2**26, ping_interval=10) as ws:
                for channel in ("level2", "market_trades"):
                    await ws.send(json.dumps({"type": "subscribe", "product_ids": list(product), "channel": channel}))
                writer.write(f"R {time.time_ns()}\n")
                while time.time() < stop:
                    raw = await asyncio.wait_for(ws.recv(), timeout=30)
                    now = time.time_ns()
                    try:
                        msg = json.loads(raw)
                        channel = msg.get("channel")
                        for event in msg.get("events", []):
                            if channel == "l2_data":
                                sym = product[event["product_id"]]
                                book = books[sym]
                                if event["type"] == "snapshot":
                                    book.bids, book.asks = {}, {}
                                stamp = None
                                for u in event["updates"]:
                                    side = book.bids if u["side"] == "bid" else book.asks
                                    price, qty = float(u["price_level"]), float(u["new_quantity"])
                                    if qty > 0:
                                        side[price] = qty
                                    else:
                                        side.pop(price, None)
                                    stamp = u["event_time"]
                                if len(book.bids) > MAX_LEVELS or len(book.asks) > MAX_LEVELS:
                                    raise ValueError("book too deep")
                                top = book.top()
                                if top and top != last_top.get(sym) and stamp:
                                    last_top[sym] = top
                                    writer.write(f"B {sym} {now} {iso_ms(stamp)} {top[0]!r} {top[1]!r}\n")
                            elif channel == "market_trades":
                                for t in event.get("trades", []):
                                    sym = product[t["product_id"]]
                                    price, size = float(t["price"]), float(t["size"])
                                    writer.write(f"T {sym} {now} {iso_ms(t['time'])} {price!r} {size!r} {t['side'][0]}\n")
                    except (KeyError, ValueError, TypeError):
                        writer.skipped += 1
        except (OSError, asyncio.TimeoutError, websockets.WebSocketException):
            await asyncio.sleep(2)
    writer.close()
    return writer.skipped


async def kraken(out: Path, stop: float):
    """Records Kraken's `book` and `trade` channels until the time `stop`, in seconds since the epoch, and returns
    the number of messages that it skipped. The book of a symbol starts again from each snapshot."""
    writer = HourlyWriter(out, "kraken")
    symbol = {v[1]: k for k, v in SYMBOLS.items()}
    while time.time() < stop:
        books = {s: Book() for s in SYMBOLS}
        last_top = {}
        try:
            async with websockets.connect(KRAKEN_URL, max_size=2**24, ping_interval=10) as ws:
                await ws.send(json.dumps({"method": "subscribe", "params": {"channel": "book", "symbol": list(symbol), "depth": KRAKEN_DEPTH}}))
                await ws.send(json.dumps({"method": "subscribe", "params": {"channel": "trade", "symbol": list(symbol)}}))
                writer.write(f"R {time.time_ns()}\n")
                while time.time() < stop:
                    raw = await asyncio.wait_for(ws.recv(), timeout=30)
                    now = time.time_ns()
                    try:
                        msg = json.loads(raw)
                        channel = msg.get("channel")
                        if channel == "book":
                            for d in msg["data"]:
                                sym = symbol[d["symbol"]]
                                book = books[sym]
                                if msg["type"] == "snapshot":
                                    book.bids, book.asks = {}, {}
                                for side, levels in ((book.bids, d.get("bids", [])), (book.asks, d.get("asks", []))):
                                    for lv in levels:
                                        price, qty = float(lv["price"]), float(lv["qty"])
                                        if qty > 0:
                                            side[price] = qty
                                        else:
                                            side.pop(price, None)
                                # The subscription covers only the best `KRAKEN_DEPTH` levels of each side. A level
                                # that moves outside them drops out of the book. The loop therefore removes the
                                # worst level of a side while the side has more than `KRAKEN_DEPTH` levels.
                                for side, best in ((book.bids, max), (book.asks, min)):
                                    while len(side) > KRAKEN_DEPTH:
                                        side.pop(min(side) if best is max else max(side))
                                top = book.top()
                                stamp = d.get("timestamp")
                                if top and top != last_top.get(sym) and stamp:
                                    last_top[sym] = top
                                    writer.write(f"B {sym} {now} {iso_ms(stamp)} {top[0]!r} {top[1]!r}\n")
                        elif channel == "trade":
                            for t in msg["data"]:
                                sym = symbol[t["symbol"]]
                                price, size = float(t["price"]), float(t["qty"])
                                writer.write(f"T {sym} {now} {iso_ms(t['timestamp'])} {price!r} {size!r} {t['side'][0]}\n")
                    except (KeyError, ValueError, TypeError):
                        writer.skipped += 1
        except (OSError, asyncio.TimeoutError, websockets.WebSocketException):
            await asyncio.sleep(2)
    writer.close()
    return writer.skipped


async def main(out: Path, seconds: float):
    """Records both venues for `seconds` seconds into `out`, and prints the number of messages that each venue
    skipped."""
    out.mkdir(parents=True, exist_ok=True)
    stop = time.time() + seconds
    skipped = await asyncio.gather(coinbase(out, stop), kraken(out, stop))
    print(json.dumps({"coinbase_skipped": skipped[0], "kraken_skipped": skipped[1]}))


if __name__ == "__main__":
    asyncio.run(main(Path(sys.argv[1]), float(sys.argv[2])))

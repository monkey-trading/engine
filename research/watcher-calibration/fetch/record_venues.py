"""Records the crypto venues' books, trades and clocks from one vantage point, as the trading server reads them.

The trading server prices BTC-USD, ETH-USD and SOL-USD from Coinbase and Kraken (`config/release/production.toml`).
It reads Coinbase on two hosts: Advanced Trade's `level2` and Exchange's `level2_batch`. It quotes them as the one
source `coinbase`. It reads Kraken's v2 `book` at depth 10. Each quote that the node logs is the mid of the top of
book, with the venue's timestamp (`crates/node/src/feeds/`). The study runs this script at several vantage points
over the same week. The recordings then show how far an independent observer's view of each venue sits from the
quotes that a node logged at the same timestamps (`derive/quotes.py`).

Usage: python -I fetch/record_venues.py <out dir> <seconds>

The script writes one gzip file for each feed and UTC hour, named `<feed>-<YYYYmmddHH>.txt.gz`. It closes each file
at the hour, so every finished hour is readable while the recording runs. The feeds are `coinbase` (Advanced
Trade), `coinbase_exchange`, `kraken` and `kraken_clock`. The last holds only `H` lines from a connection of its
own. Lines are space-separated:

    B <symbol> <receive ns> <venue ms> <best bid> <best ask>     top of book changed (prices as the venue wrote them)
    K <symbol> <receive ns> <venue ms>                           the book changed below an unchanged top, at most once
                                                                 a second a symbol
    T <symbol> <receive ns> <venue ms> <price> <size> <side> <id> a trade
    H <receive ns> <venue ms>                                    the venue's clock: a heartbeat or a ping's answer
    P <receive ns> <round trip us>                               a WebSocket ping answered
    R <receive ns> <reason>                                      connection (re)opened, closed or its book reset

An `H` line in `kraken_clock` has a third field, the round trip in microseconds.

`receive ns` is this machine's wall clock, in nanoseconds, when the frame was read. Messages are untrusted. The
script skips and counts a message that does not parse as the documented shape. It does not write a crossed book,
which is a book whose bid is at or above its ask. A Coinbase sequence gap or a Kraken checksum mismatch resets the
connection, as the trading server's adapters do.

This script does not compute quote distances or any other result. `derive/quotes.py` does that.
"""

import asyncio
import gzip
import heapq
import json
import os
import signal
import sys
import time
import zlib
from datetime import datetime, timezone
from decimal import Decimal
from pathlib import Path

import websockets

SYMBOLS = {"BTC": ("BTC-USD", "BTC/USD"), "ETH": ("ETH-USD", "ETH/USD"), "SOL": ("SOL-USD", "SOL/USD")}
COINBASE_URL = "wss://advanced-trade-ws.coinbase.com"
EXCHANGE_URL = "wss://ws-feed.exchange.coinbase.com"
KRAKEN_URL = "wss://ws.kraken.com/v2"
KRAKEN_DEPTH = 10
MAX_LEVELS = 200_000
PING_EVERY = 5.0
READ_TIMEOUT = 30.0


WRITERS = []


class HourlyWriter:
    """Appends lines to one gzip file per feed and UTC hour."""

    def __init__(self, out: Path, feed: str):
        self.out, self.feed = out, feed
        self.hour, self.fh = None, None
        self.skipped = 0
        WRITERS.append(self)

    def write(self, line: str):
        hour = datetime.now(timezone.utc).strftime("%Y%m%d%H")
        if hour != self.hour:
            if self.fh:
                self.fh.close()
            self.hour = hour
            self.fh = gzip.open(self.out / f"{self.feed}-{hour}.txt.gz", "at")
        self.fh.write(line)

    def close(self):
        if self.fh:
            self.fh.close()
            self.fh = None


def iso_ms(text: str) -> int:
    """Returns the milliseconds since the epoch of an RFC 3339 UTC timestamp.

    The timestamp may have up to nanosecond digits. The function truncates them to milliseconds.
    """
    head, _, frac = text.rstrip("Z").partition(".")
    base = datetime.strptime(head, "%Y-%m-%dT%H:%M:%S").replace(tzinfo=timezone.utc)
    return int(base.timestamp()) * 1000 + int((frac + "000")[:3])


class Side:
    """One side of a book, with its levels by price. A heap with lazy deletion finds the best level."""

    def __init__(self, bid: bool):
        self.sign = -1.0 if bid else 1.0  # The heap is a min-heap, so the bid side stores negated prices.
        self.levels = {}  # Maps a price to a tuple of the quantity and the price text.
        self.heap = []

    def set(self, text: str, qty: float):
        """Sets the quantity at a price, and removes the level when the quantity is zero.

        Raises `ValueError` for a price that is not positive or is not a number, for a negative quantity, and for a
        side with more than `MAX_LEVELS` levels.
        """
        price = float(text)
        if not (price > 0 and qty >= 0) or price != price:
            raise ValueError("bad level")
        if qty > 0:
            if price not in self.levels:
                heapq.heappush(self.heap, self.sign * price)
            self.levels[price] = (qty, text)
            if len(self.levels) > MAX_LEVELS:
                raise ValueError("book too deep")
        else:
            self.levels.pop(price, None)
        if len(self.heap) > 4 * len(self.levels) + 64:
            self.heap = [self.sign * p for p in self.levels]
            heapq.heapify(self.heap)

    def best(self):
        """Returns the best (price, price text), or None when the side has no levels."""
        while self.heap:
            price = self.sign * self.heap[0]
            if price in self.levels:
                return price, self.levels[price][1]
            heapq.heappop(self.heap)
        return None

    def ordered(self, n):
        """Returns the best `n` levels as (price text, quantity) pairs, from the best level outwards."""
        prices = sorted(self.levels, key=lambda p: self.sign * p)[:n]
        return [(self.levels[p][1], self.levels[p][0]) for p in prices]

    def trim(self, n):
        """Removes every level beyond the best `n`."""
        for price in sorted(self.levels, key=lambda p: self.sign * p)[n:]:
            del self.levels[price]


class Book:
    """A book of bids and asks for one symbol."""

    def __init__(self):
        self.bids, self.asks = Side(True), Side(False)

    def top(self):
        """Returns the best bid and ask as price texts, or None when either side is empty or the book is crossed."""
        bid, ask = self.bids.best(), self.asks.best()
        if not bid or not ask or bid[0] >= ask[0]:
            return None
        return bid[1], ask[1]


class Reset(Exception):
    """Raised when the stored book may not match the venue's, so the connection must reopen to get a fresh snapshot.

    There are five cases. One is a bad frame part way through a book update. Another is a venue error message. The
    others are a gap in Coinbase's sequence numbers, a rejected Kraken subscription and a Kraken checksum mismatch.
    """


async def pinger(ws, writer):
    """Sends a WebSocket ping every `PING_EVERY` seconds and writes a `P` line with the round trip of each answer."""
    while True:
        await asyncio.sleep(PING_EVERY)
        start = time.perf_counter_ns()
        waiter = await ws.ping()
        await asyncio.wait_for(waiter, timeout=READ_TIMEOUT)
        writer.write(f"P {time.time_ns()} {(time.perf_counter_ns() - start) // 1000}\n")


def fresh_state() -> dict:
    """Returns the state of a new connection.

    The state holds its books, last tops, sequence number and the symbol being updated.

    `updating` is the symbol of the book that the current frame is changing, or None.
    """
    return {"books": {s: Book() for s in SYMBOLS}, "last_top": {}, "sequence": None, "updating": None}


def handle_frame(handle, raw, now, state, writer):
    """Hands a frame to `handle`.

    A frame that is not in the documented shape is skipped and counted. A frame that fails part way through a book
    leaves the book unknown. The function then raises `Reset`, so the connection starts again from a fresh
    snapshot, as the trading server's adapters do.
    """
    try:
        handle(raw, now, state, writer)
    except (KeyError, ValueError, TypeError, IndexError, ArithmeticError):
        writer.skipped += 1
        if state["updating"]:
            raise Reset(f"bad book frame {state['updating']}")


async def run_feed(name, url, subscribe, handle, out: Path, stop: float, max_size=2**26):
    """Keeps one connection open until the time `stop`, and hands every frame to `handle`.

    After a reset or a dropped connection, the function waits and reconnects. A connection that opens sets the wait
    back to half a second. A `Reset` after a successful open therefore always waits half a second, even from a venue
    that accepts each connection and then resets it. The wait doubles, up to 30 seconds, only across consecutive
    failures to connect. Returns the number of skipped frames.
    """
    writer = HourlyWriter(out, name)
    backoff = 0.5
    while time.time() < stop:
        state = fresh_state()
        ping_task = None
        try:
            async with websockets.connect(url, max_size=max_size, ping_interval=None, open_timeout=10) as ws:
                for message in subscribe():
                    await ws.send(json.dumps(message))
                writer.write(f"R {time.time_ns()} open\n")
                ping_task = asyncio.create_task(pinger(ws, writer))
                backoff = 0.5
                while time.time() < stop:
                    if ping_task.done():
                        ping_task.result()
                    raw = await asyncio.wait_for(ws.recv(), timeout=READ_TIMEOUT)
                    now = time.time_ns()
                    handle_frame(handle, raw, now, state, writer)
        except Reset as reset:
            # A reset waits for the same backoff as a dropped connection. A venue that keeps rejecting the connection
            # is therefore not asked again at once.
            writer.write(f"R {time.time_ns()} reset:{str(reset).replace(' ', '_')}\n")
            await asyncio.sleep(backoff)
            backoff = min(backoff * 2, 30.0)
        except (OSError, asyncio.TimeoutError, websockets.WebSocketException) as error:
            writer.write(f"R {time.time_ns()} closed:{type(error).__name__}\n")
            await asyncio.sleep(backoff)
            backoff = min(backoff * 2, 30.0)
        finally:
            if ping_task:
                ping_task.cancel()
    writer.close()
    return writer.skipped


KEEPALIVE_MS = 1_000


def write_top(writer, state, sym, now, venue_ms):
    """Writes a `B` line when the top changes.

    When the top is unchanged, the function writes a `K` line with the update's timestamp, at most once for each
    `KEEPALIVE_MS` milliseconds of venue time. A reader then knows that the book was fresh while its top stood.
    """
    top = state["books"][sym].top()
    if not top:
        return
    if top != state["last_top"].get(sym):
        state["last_top"][sym] = top
        state.setdefault("written", {})[sym] = venue_ms
        writer.write(f"B {sym} {now} {venue_ms} {top[0]} {top[1]}\n")
    elif venue_ms - state.setdefault("written", {}).get(sym, 0) >= KEEPALIVE_MS:
        state["written"][sym] = venue_ms
        writer.write(f"K {sym} {now} {venue_ms}\n")


# Coinbase Advanced Trade. The script reads three channels. `level2` gives changes, each with the update's event
# time. `market_trades` gives trades. `heartbeats` gives the server's time. One `sequence_num` runs across the
# connection's channels.
COINBASE_PRODUCTS = {v[0]: k for k, v in SYMBOLS.items()}


def coinbase_subscribe():
    """Returns the subscription messages for Advanced Trade's three channels."""
    return [
        {"type": "subscribe", "product_ids": list(COINBASE_PRODUCTS), "channel": channel}
        for channel in ("level2", "market_trades", "heartbeats")
    ]


def coinbase_handle(raw, now, state, writer):
    """Handles one Advanced Trade frame received at `now` nanoseconds, and writes its lines.

    Raises `Reset` on an error message and on a gap in the sequence numbers.
    """
    msg = json.loads(raw)
    if msg.get("type") == "error":
        raise Reset(f"error {msg.get('message', '')}"[:80])
    seq = msg.get("sequence_num")
    if seq is not None:
        if state["sequence"] is not None and seq != state["sequence"] + 1:
            raise Reset(f"gap {state['sequence']}->{seq}")
        state["sequence"] = seq
    channel = msg.get("channel")
    for event in msg.get("events", []):
        if channel == "l2_data":
            sym = COINBASE_PRODUCTS[event["product_id"]]
            book = state["books"][sym]
            if event["type"] == "snapshot":
                state["books"][sym] = book = Book()
            state["updating"] = sym
            stamp = None
            for u in event["updates"]:
                side = book.bids if u["side"] == "bid" else book.asks
                side.set(u["price_level"], float(u["new_quantity"]))
                stamp = max(stamp or 0, iso_ms(u["event_time"]))
            if stamp:
                write_top(writer, state, sym, now, stamp)
            state["updating"] = None
        elif channel == "market_trades":
            for t in event.get("trades", []):
                sym = COINBASE_PRODUCTS[t["product_id"]]
                float(t["price"]), float(t["size"])
                writer.write(f"T {sym} {now} {iso_ms(t['time'])} {t['price']} {t['size']} {t['side'][0]} {t['trade_id']}\n")
        elif channel == "heartbeats":
            stamp = event["current_time"].split(" +")[0].replace(" ", "T")
            head, _, frac = stamp.partition(".")
            writer.write(f"H {now} {iso_ms(head + '.' + frac[:9] + 'Z')}\n")


# Coinbase Exchange. The script reads three channels. `level2_batch` gives changes every 50 ms, each with the
# message's time. `matches` gives trades. The per-product `heartbeat` channel gives the time. The feed does not
# number its messages, so the script does not check for gaps.
def exchange_subscribe():
    """Returns the subscription message for Exchange's three channels."""
    return [{"type": "subscribe", "product_ids": list(COINBASE_PRODUCTS), "channels": ["level2_batch", "matches", "heartbeat"]}]


def exchange_handle(raw, now, state, writer):
    """Handles one Exchange frame received at `now` nanoseconds, and writes its lines.

    Raises `Reset` on an error message. Only the `BTC-USD` heartbeat is written as an `H` line.
    """
    msg = json.loads(raw)
    kind = msg.get("type")
    if kind == "error":
        raise Reset(f"error {msg.get('message', '')}"[:80])
    if kind == "snapshot":
        sym = COINBASE_PRODUCTS[msg["product_id"]]
        state["books"][sym] = book = Book()
        state["updating"] = sym
        for price, size in msg["bids"]:
            book.bids.set(price, float(size))
        for price, size in msg["asks"]:
            book.asks.set(price, float(size))
        state["last_top"].pop(sym, None)
        state["updating"] = None
    elif kind == "l2update":
        sym = COINBASE_PRODUCTS[msg["product_id"]]
        book = state["books"][sym]
        state["updating"] = sym
        for side, price, size in msg["changes"]:
            (book.bids if side == "buy" else book.asks).set(price, float(size))
        write_top(writer, state, sym, now, iso_ms(msg["time"]))
        state["updating"] = None
    elif kind in ("match", "last_match"):
        sym = COINBASE_PRODUCTS[msg["product_id"]]
        float(msg["price"]), float(msg["size"])
        # Exchange gives the maker's side, so the taker's side is the opposite.
        taker = "b" if msg["side"] == "sell" else "s"
        writer.write(f"T {sym} {now} {iso_ms(msg['time'])} {msg['price']} {msg['size']} {taker} {msg['trade_id']}\n")
    elif kind == "heartbeat" and msg.get("product_id") == "BTC-USD":
        writer.write(f"H {now} {iso_ms(msg['time'])}\n")


# Kraken v2. The script reads two channels and one method. `book` is at depth 10, and every message carries a CRC32
# of the top ten levels of each side. `trade` gives trades. The answer to an application-level ping gives the
# venue's clock in its `time_out` field.
KRAKEN_PAIRS = {v[1]: k for k, v in SYMBOLS.items()}


def kraken_subscribe():
    """Returns the subscription messages for Kraken's `book` and `trade` channels."""
    return [
        {"method": "subscribe", "params": {"channel": "book", "symbol": list(KRAKEN_PAIRS), "depth": KRAKEN_DEPTH}},
        {"method": "subscribe", "params": {"channel": "trade", "symbol": list(KRAKEN_PAIRS)}},
    ]


def plain(number) -> str:
    """Returns a JSON number's text as Kraken wrote it, at the pair's precision, without an exponent."""
    return format(number, "f")


def kraken_checksum(book: Book) -> int:
    """Returns the CRC32 of the top ten levels of each side, in the form that Kraken's checksum uses."""
    def digits(text):
        return text.replace(".", "").lstrip("0")

    # Each level is a (price text, quantity text) pair on a Kraken book (`KrakenSide`). The asks come first, from the
    # best ask up, and then the bids, from the best bid down.
    parts = [digits(price) + digits(qty) for price, qty in book.asks.ordered(KRAKEN_DEPTH)]
    parts += [digits(price) + digits(qty) for price, qty in book.bids.ordered(KRAKEN_DEPTH)]
    return zlib.crc32("".join(parts).encode()) & 0xFFFFFFFF


class KrakenSide(Side):
    """Kraken's side. The checksum covers each quantity as written, so the side stores the quantity as text.

    The text takes the place of the number in each level.
    """

    def set(self, text: str, qty_text: str):
        super().set(text, float(qty_text))
        price = float(text)
        if price in self.levels:
            self.levels[price] = (qty_text, text)


class KrakenBook(Book):
    """A book whose sides store the quantity text that Kraken's checksum needs."""

    def __init__(self):
        self.bids, self.asks = KrakenSide(True), KrakenSide(False)


def kraken_handle(raw, now, state, writer):
    """Handles one Kraken frame received at `now` nanoseconds, and writes its lines.

    Raises `Reset` when a subscription is rejected and when a book's checksum does not match.
    """
    msg = json.loads(raw, parse_float=Decimal)
    channel = msg.get("channel")
    if msg.get("method") == "pong":
        writer.write(f"H {now} {iso_ms(msg['time_out'])}\n")
        return
    if msg.get("method") == "subscribe" and not msg.get("success", True):
        raise Reset(f"refused {msg.get('error', '')}"[:80])
    if channel == "book":
        for d in msg["data"]:
            sym = KRAKEN_PAIRS[d["symbol"]]
            if msg["type"] == "snapshot" or not isinstance(state["books"][sym], KrakenBook):
                state["books"][sym] = KrakenBook()
                state["last_top"].pop(sym, None)
            book = state["books"][sym]
            state["updating"] = sym
            for side, levels in ((book.bids, d.get("bids", [])), (book.asks, d.get("asks", []))):
                for lv in levels:
                    side.set(plain(lv["price"]), plain(lv["qty"]))
            book.bids.trim(KRAKEN_DEPTH)
            book.asks.trim(KRAKEN_DEPTH)
            if kraken_checksum(book) != int(d["checksum"]):
                raise Reset(f"checksum {sym}")
            stamp = d.get("timestamp")
            if stamp:
                write_top(writer, state, sym, now, iso_ms(stamp))
            state["updating"] = None
    elif channel == "trade":
        for t in msg["data"]:
            sym = KRAKEN_PAIRS[t["symbol"]]
            writer.write(
                f"T {sym} {now} {iso_ms(t['timestamp'])} {plain(t['price'])} {plain(t['qty'])} {t['side'][0]} {t['trade_id']}\n"
            )


async def kraken_clock(out: Path, stop: float):
    """Asks Kraken for its clock every `PING_EVERY` seconds on a connection of its own.

    The book's connection then has the same shape as the trading server's. The function writes an `H` line with the
    round trip in microseconds, and returns the number of skipped frames, which is always zero.
    """
    writer = HourlyWriter(out, "kraken_clock")
    while time.time() < stop:
        try:
            async with websockets.connect(KRAKEN_URL, ping_interval=None, open_timeout=10) as ws:
                while time.time() < stop:
                    start = time.perf_counter_ns()
                    await ws.send(json.dumps({"method": "ping", "req_id": 1}))
                    while True:
                        msg = json.loads(await asyncio.wait_for(ws.recv(), timeout=READ_TIMEOUT))
                        if msg.get("method") == "pong":
                            break
                    now = time.time_ns()
                    writer.write(f"H {now} {iso_ms(msg['time_out'])} {(time.perf_counter_ns() - start) // 1000}\n")
                    await asyncio.sleep(PING_EVERY)
        except (OSError, KeyError, ValueError, asyncio.TimeoutError, websockets.WebSocketException):
            await asyncio.sleep(5)
    writer.close()
    return writer.skipped


def shut():
    """Closes every hour file, so the hour that a stop interrupts ends in a whole gzip member, then exits."""
    for writer in WRITERS:
        writer.close()
    os._exit(0)


async def main(out: Path, seconds: float):
    """Records the four feeds into `out` for `seconds`, then prints the number of frames that each one skipped."""
    out.mkdir(parents=True, exist_ok=True)
    loop = asyncio.get_running_loop()
    for sig in (signal.SIGTERM, signal.SIGINT):
        loop.add_signal_handler(sig, shut)
    stop = time.time() + seconds
    skipped = await asyncio.gather(
        run_feed("coinbase", COINBASE_URL, coinbase_subscribe, coinbase_handle, out, stop),
        run_feed("coinbase_exchange", EXCHANGE_URL, exchange_subscribe, exchange_handle, out, stop),
        run_feed("kraken", KRAKEN_URL, kraken_subscribe, kraken_handle, out, stop, max_size=2**24),
        kraken_clock(out, stop),
    )
    names = ("coinbase", "coinbase_exchange", "kraken", "kraken_clock")
    print(json.dumps({f"{n}_skipped": s for n, s in zip(names, skipped)}))


if __name__ == "__main__":
    asyncio.run(main(Path(sys.argv[1]), float(sys.argv[2])))

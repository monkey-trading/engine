"""Records the crypto venues' books, trades and clocks as the trading server reads them, from one vantage point.

The trading server prices BTC-USD, ETH-USD and SOL-USD from Coinbase and Kraken (`config/release/production.toml`):
Coinbase on two hosts, Advanced Trade's `level2` and Exchange's `level2_batch`, quoted as the one source `coinbase`,
and Kraken's v2 `book` at depth 10. Each logged quote is the top of book's mid, stamped with the venue's time
(`crates/node/src/feeds/`). Run at several vantage points over the same week, the recordings say how far an
independent observer's view of each venue sits from the quotes a node logged at the same stamps
(`derive/quotes.py`).

Usage: python -I fetch/record_venues.py <out dir> <seconds>

Writes one gzip file per feed and UTC hour, `<feed>-<YYYYmmddHH>.txt.gz`, closed at the hour so every finished
hour is readable while the recording runs. Feeds are `coinbase` (Advanced Trade), `coinbase_exchange` and
`kraken`. Lines, space-separated:

    B <symbol> <receive ns> <venue ms> <best bid> <best ask>     top of book changed (prices as the venue wrote them)
    K <symbol> <receive ns> <venue ms>                           the book changed below an unchanged top, at most once
                                                                 a second a symbol
    T <symbol> <receive ns> <venue ms> <price> <size> <side> <id> a trade
    H <receive ns> <venue ms>                                    the venue's clock: a heartbeat or a ping's answer
    P <receive ns> <round trip us>                               a WebSocket ping answered
    R <receive ns> <reason>                                      connection (re)opened or its book reset

`receive ns` is this machine's wall clock when the frame was read. Messages are untrusted: anything that does
not parse as the documented shape is skipped and counted, a crossed book (bid at or above ask) is not written,
a Coinbase sequence gap or a Kraken checksum mismatch resets the connection, as the trading server's adapters do.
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
    """Milliseconds since the epoch of an RFC 3339 UTC stamp with up to nanosecond digits."""
    head, _, frac = text.rstrip("Z").partition(".")
    base = datetime.strptime(head, "%Y-%m-%dT%H:%M:%S").replace(tzinfo=timezone.utc)
    return int(base.timestamp()) * 1000 + int((frac + "000")[:3])


class Side:
    """One side of a book: levels by price, the best found through a heap with lazy deletion."""

    def __init__(self, bid: bool):
        self.sign = -1.0 if bid else 1.0
        self.levels = {}  # price -> (quantity, price text)
        self.heap = []

    def set(self, text: str, qty: float):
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
        while self.heap:
            price = self.sign * self.heap[0]
            if price in self.levels:
                return price, self.levels[price][1]
            heapq.heappop(self.heap)
        return None

    def ordered(self, n):
        prices = sorted(self.levels, key=lambda p: self.sign * p)[:n]
        return [(self.levels[p][1], self.levels[p][0]) for p in prices]

    def trim(self, n):
        for price in sorted(self.levels, key=lambda p: self.sign * p)[n:]:
            del self.levels[price]


class Book:
    def __init__(self):
        self.bids, self.asks = Side(True), Side(False)

    def top(self):
        bid, ask = self.bids.best(), self.asks.best()
        if not bid or not ask or bid[0] >= ask[0]:
            return None
        return bid[1], ask[1]


class Reset(Exception):
    """The kept book no longer matches the venue's: reconnect for a fresh snapshot."""


async def pinger(ws, writer):
    while True:
        await asyncio.sleep(PING_EVERY)
        start = time.perf_counter_ns()
        waiter = await ws.ping()
        await asyncio.wait_for(waiter, timeout=READ_TIMEOUT)
        writer.write(f"P {time.time_ns()} {(time.perf_counter_ns() - start) // 1000}\n")


def fresh_state() -> dict:
    """A connection's books, last tops, sequence number and the book a frame is updating, if any."""
    return {"books": {s: Book() for s in SYMBOLS}, "last_top": {}, "sequence": None, "updating": None}


def handle_frame(handle, raw, now, state, writer):
    """Hands a frame to `handle`. A frame not in the documented shape is skipped and counted; one that fails part
    way through a book leaves the book unknown, so the connection starts again from a fresh snapshot, as the trading
    server's adapters do."""
    try:
        handle(raw, now, state, writer)
    except (KeyError, ValueError, TypeError, IndexError, ArithmeticError):
        writer.skipped += 1
        if state["updating"]:
            raise Reset(f"bad book frame {state['updating']}")


async def run_feed(name, url, subscribe, handle, out: Path, stop: float, max_size=2**26):
    """Keeps one connection open until `stop`, reconnecting with backoff, and hands every frame to `handle`."""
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
            # A venue that keeps refusing is not asked again at once: the same backoff as a dropped connection.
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
    """Writes the top when it changes, and otherwise the update's stamp at most once a `KEEPALIVE_MS`, so a reader
    knows the book was fresh while its top stood."""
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


# Coinbase Advanced Trade: `level2` changes stamped with each update's event time, `market_trades`, and the
# `heartbeats` channel's server time. One `sequence_num` runs across the connection's channels.
COINBASE_PRODUCTS = {v[0]: k for k, v in SYMBOLS.items()}


def coinbase_subscribe():
    return [
        {"type": "subscribe", "product_ids": list(COINBASE_PRODUCTS), "channel": channel}
        for channel in ("level2", "market_trades", "heartbeats")
    ]


def coinbase_handle(raw, now, state, writer):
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


# Coinbase Exchange: `level2_batch` changes every 50 ms stamped with the message's time, `matches` (trades), and
# the per-product `heartbeat` channel's time. The feed numbers no messages.
def exchange_subscribe():
    return [{"type": "subscribe", "product_ids": list(COINBASE_PRODUCTS), "channels": ["level2_batch", "matches", "heartbeat"]}]


def exchange_handle(raw, now, state, writer):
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
        taker = "b" if msg["side"] == "sell" else "s"  # Exchange names the maker's side
        writer.write(f"T {sym} {now} {iso_ms(msg['time'])} {msg['price']} {msg['size']} {taker} {msg['trade_id']}\n")
    elif kind == "heartbeat" and msg.get("product_id") == "BTC-USD":
        writer.write(f"H {now} {iso_ms(msg['time'])}\n")


# Kraken v2: `book` at depth 10 with a CRC32 of the top ten levels a side after every message, `trade`, and the
# answer to an application-level ping, whose `time_out` is the venue's clock.
KRAKEN_PAIRS = {v[1]: k for k, v in SYMBOLS.items()}


def kraken_subscribe():
    return [
        {"method": "subscribe", "params": {"channel": "book", "symbol": list(KRAKEN_PAIRS), "depth": KRAKEN_DEPTH}},
        {"method": "subscribe", "params": {"channel": "trade", "symbol": list(KRAKEN_PAIRS)}},
    ]


def plain(number) -> str:
    """A JSON number's text, as Kraken wrote it at the pair's precision."""
    return format(number, "f")


def kraken_checksum(book: Book) -> int:
    def digits(text):
        return text.replace(".", "").lstrip("0")

    # Each level is (price text, quantity text) on a Kraken book (`KrakenSide`): asks from the best up, then bids.
    parts = [digits(price) + digits(qty) for price, qty in book.asks.ordered(KRAKEN_DEPTH)]
    parts += [digits(price) + digits(qty) for price, qty in book.bids.ordered(KRAKEN_DEPTH)]
    return zlib.crc32("".join(parts).encode()) & 0xFFFFFFFF


class KrakenSide(Side):
    """Kraken's checksum covers each quantity as written, so the text is kept beside the number."""

    def set(self, text: str, qty_text: str):
        super().set(text, float(qty_text))
        price = float(text)
        if price in self.levels:
            self.levels[price] = (qty_text, text)


class KrakenBook(Book):
    def __init__(self):
        self.bids, self.asks = KrakenSide(True), KrakenSide(False)


def kraken_handle(raw, now, state, writer):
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
    """Asks Kraken for its clock every five seconds on a connection of its own, so the book's connection is the
    trading server's shape."""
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
    """Closes every hour file, so the hour a stop interrupts ends in a whole gzip member, then exits."""
    for writer in WRITERS:
        writer.close()
    os._exit(0)


async def main(out: Path, seconds: float):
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

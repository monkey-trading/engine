"""Saves Kraken's one-minute candles for BTC, ETH and SOL against USD while the endpoint still serves them.

Kraken's public OHLC endpoint serves only the newest 720 intervals, which are twelve hours of one-minute candles. A
voter therefore cannot read an older candle. The script saves every minute of the recorded week when it runs every few
hours beside the recording. `derive/references.py` reads the saved candles for the rule "Kraken's published candle 1m".

Usage: python -I fetch/kraken_ohlc.py <out dir>

Writes `kraken-ohlc-<pair>-<unix s>.json.gz` for each pair. The file holds the endpoint's answer as received. The script
writes it only when the answer has the documented shape. In that shape, the first key of `result` that is not `last`
holds a list of `[time, open, high, low, close, vwap, volume, count]` rows. The script checks that the list is not
empty, that each row has eight fields, and that each row's open and close prices are positive. The script reads at most
16 MiB of an answer. It tries each pair up to five times, with a longer wait after each failure, and skips a pair that
fails five times.

The script does not fetch trades, which `fetch/history.py` does. It does not read the candles back, which
`derive/references.py` does.
"""

import gzip
import json
import sys
import time
import urllib.request
from pathlib import Path

PAIRS = ("XBTUSD", "ETHUSD", "SOLUSD")
URL = "https://api.kraken.com/0/public/OHLC?pair={pair}&interval=1"


def fetch(pair: str) -> bytes:
    request = urllib.request.Request(URL.format(pair=pair), headers={"User-Agent": "research-recorder"})
    with urllib.request.urlopen(request, timeout=30) as response:
        body = response.read(16 * 2**20)
    msg = json.loads(body)
    if msg.get("error"):
        raise ValueError(f"{pair}: {msg['error']}")
    rows = [v for k, v in msg["result"].items() if k != "last"][0]
    if not rows or any(float(r[1]) <= 0 or float(r[4]) <= 0 or len(r) != 8 for r in rows):
        raise ValueError(f"{pair}: unexpected rows")
    return body


def main(out: Path):
    out.mkdir(parents=True, exist_ok=True)
    stamp = int(time.time())
    for pair in PAIRS:
        for attempt in range(5):
            try:
                body = fetch(pair)
                break
            except (OSError, ValueError, KeyError, IndexError) as error:
                print(f"{pair}: {error}", file=sys.stderr)
                time.sleep(10 * (attempt + 1))
        else:
            continue
        with gzip.open(out / f"kraken-ohlc-{pair}-{stamp}.json.gz", "wb") as fh:
            fh.write(body)
        time.sleep(2)


if __name__ == "__main__":
    main(Path(sys.argv[1]))

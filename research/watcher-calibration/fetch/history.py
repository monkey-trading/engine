"""Fetches the venues' published trades for every recorded hour, which is the history that a voter can read after the
fact.

For each UTC hour from the first hour to the last hour given, the script pulls every Coinbase Exchange trade and every
Kraken trade of BTC-USD, ETH-USD and SOL-USD. The pull runs from `LEAD_S` seconds before the hour to `TAIL_S` seconds
after it. It uses the rogue-operator study's checked pulls (`research/rogue-operator/fetch/history.py`). Those pulls
page Coinbase back by trade id and Kraken forward by time. They check each trade's price, size and time, retry a failing
page, and never write a failing hour. Coinbase's Advanced Trade and Exchange report the same trades, so one pull serves
the `coinbase` source.

Usage: python -I fetch/history.py <raw dir> <first hour YYYYmmddHH> <last hour YYYYmmddHH>

Writes `<raw>/history/<venue>/<market>/<hour>.jsonl.gz`, with one `[ms, price, size]` on each line. The script keeps a
file that already exists, so an interrupted pull resumes.

The script does not pull Kraken's candles, which `fetch/kraken_ohlc.py` saves. It does not read the trades back, which
`derive/references.py` does. It pulls Coinbase Exchange trades only, and does not pull Advanced Trade separately.
"""

import importlib.util
import sys
from datetime import datetime, timedelta, timezone
from pathlib import Path

ROGUE = Path(__file__).resolve().parents[2] / "rogue-operator" / "fetch" / "history.py"
LEAD_S, TAIL_S = 60, 60


def rogue_history():
    spec = importlib.util.spec_from_file_location("rogue_history", ROGUE)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def hours(first: str, last: str):
    """Yields the start of each UTC hour from `first` to `last`, inclusive, as a datetime."""
    t = datetime.strptime(first, "%Y%m%d%H").replace(tzinfo=timezone.utc)
    end = datetime.strptime(last, "%Y%m%d%H").replace(tzinfo=timezone.utc)
    while t <= end:
        yield t
        t += timedelta(hours=1)


def main(raw: Path, first: str, last: str):
    h = rogue_history()
    for start in hours(first, last):
        t0 = int(start.timestamp() * 1000) - LEAD_S * 1000
        t1 = int(start.timestamp() * 1000) + 3_600_000 + TAIL_S * 1000
        name = start.strftime("%Y%m%d%H")
        for market, pair in h.MARKETS.items():
            for venue, pull in (("coinbase", lambda: h.coinbase_hour(market, t0, t1)),
                                ("kraken", lambda: h.kraken_hour(pair, t0, t1))):
                path = raw / "history" / venue / market / f"{name}.jsonl.gz"
                if path.exists():
                    continue
                h.write_rows(path, pull())
        print(name, flush=True)


if __name__ == "__main__":
    main(Path(sys.argv[1]), sys.argv[2], sys.argv[3])

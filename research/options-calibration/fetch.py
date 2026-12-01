"""Raw pulls for the options calibration (data/raw/, gitignored).

Usage (from a virtualenv with requirements.txt, in this directory):
    python -I fetch.py dvol                       the volatility index, hourly since 2021-04 and per minute for months
    python -I fetch.py trades --currency BTC|ETH  option trades with IVs: two hours a day, every seventh day whole
    python -I fetch.py index                      Coinbase one-minute candles, BTC-USD and ETH-USD, over the cap study's hours
    python -I fetch.py hours                      Coinbase hourly candles from 2021-04 to the cap study's first hour
"""

import argparse
import sys
from datetime import datetime, timedelta, timezone
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from opts import fetch  # noqa: E402
from opts.common import CAP_BARS, HISTORY_START, ms  # noqa: E402


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("stage", choices=["dvol", "trades", "index", "hours"])
    ap.add_argument("--currency", choices=["BTC", "ETH"])
    args = ap.parse_args()
    now = datetime.now(timezone.utc).replace(minute=0, second=0, microsecond=0)
    if args.stage == "dvol":
        fetch.stage_dvol(ms(now))
    elif args.stage == "trades":
        fetch.stage_trades(args.currency, HISTORY_START, (now - timedelta(days=2)).replace(hour=0))
    elif args.stage == "hours":
        import numpy as np

        z = np.load(CAP_BARS, allow_pickle=False)
        for sym in ("BTC-USD", "ETH-USD"):
            fetch.stage_hours(sym, HISTORY_START, datetime.fromisoformat(str(z["week0"])))
    else:
        import numpy as np

        z = np.load(CAP_BARS, allow_pickle=False)
        first = datetime.fromisoformat(str(z["week0"]))
        last = first + timedelta(hours=int(z["bars"].shape[0]))
        for sym in ("BTC-USD", "ETH-USD"):
            fetch.stage_index(sym, first, last)


if __name__ == "__main__":
    main()

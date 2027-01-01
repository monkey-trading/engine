"""This command pulls the raw data of the options calibration into `data/raw/`, which git ignores.

Run it from a virtualenv with `requirements.txt`, in this directory. Each stage calls a function of `opts.fetch`.
A stage skips the files that are already on disk, except `depth`, which adds snapshots on each run.

    python -I fetch.py dvol
        Pulls the volatility index, hourly since April 2021 and per minute for the last months.
    python -I fetch.py trades --currency BTC|ETH [--from YYYY-MM-DD] [--windows-only]
        Pulls option trades with their implied volatilities. Each day has two hours of trades, and every seventh day
        is whole, counted from the first day pulled. The optional `--from` starts at a later day. The flag
        `--windows-only` pulls the two hours alone.
    python -I fetch.py index
        Pulls Coinbase's one-minute candles for BTC-USD and ETH-USD over the hours of the cap study's bars.
    python -I fetch.py hours
        Pulls Coinbase's hourly candles from April 2021 to the first hour of the cap study's bars.
    python -I fetch.py short --currency BTC|ETH
        Pulls the six hours before each day's 08:00 UTC expiry, from January 2023.
    python -I fetch.py depth [--snapshots N] [--every S]
        Pulls the order books of both venues, N snapshots (24 by default) S seconds apart (900 by default).

This command does not read the files that it pulls. `run.py` and the modules of `opts/` read them.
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
    ap.add_argument("stage", choices=["dvol", "trades", "index", "hours", "short", "depth"])
    ap.add_argument("--currency", choices=["BTC", "ETH"])
    ap.add_argument("--from", dest="first", type=lambda v: datetime.strptime(v, "%Y-%m-%d").replace(tzinfo=timezone.utc))
    ap.add_argument("--windows-only", action="store_true")
    ap.add_argument("--snapshots", type=int, default=24)
    ap.add_argument("--every", type=int, default=900)
    args = ap.parse_args()
    now = datetime.now(timezone.utc).replace(minute=0, second=0, microsecond=0)
    if args.stage == "dvol":
        fetch.stage_dvol(ms(now))
    elif args.stage == "trades":
        fetch.stage_trades(args.currency, args.first or HISTORY_START, (now - timedelta(days=2)).replace(hour=0), args.windows_only)
    elif args.stage == "short":
        fetch.stage_short(args.currency, fetch.SHORT_FIRST, (now - timedelta(days=2)).replace(hour=0))
    elif args.stage == "depth":
        fetch.stage_depth(args.snapshots, args.every)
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
